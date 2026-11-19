// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A Python object of the host and how a port calls it.
//!
//! The adapters read nothing of the object's type: a method is looked up by
//! name at the moment of each call (`getattr(obj, name)(...)`), the way the
//! reference calls `self.llm.count_tokens(...)` - duck typing, and an
//! attribute assigned on the instance after the object was handed over is
//! seen by the next call.
//!
//! Every call is described by a [`Shape`]: the Protocol and method of the
//! pin, sync or async, and the names of the arguments the adapter passes.
//! The adapters call only through a shape, so the table
//! ([`super::shapes`]) is what they do; the binding's tests check it against
//! the pin's Protocols and against the classes of a real host.
//!
//! * **async** - [`HostObj::call_async`]: the consumer's task makes the call
//!   and steps the coroutine it returns itself (the trampoline,
//!   [`DriveShared::inline`]); interrupting the future throws
//!   `CancelledError` into the host's coroutine, which is then awaited to its
//!   end;
//! * **sync** - [`HostObj::call_sync`]: by default the same trampoline, the
//!   worker waiting until the consumer's task has run the method
//!   ([`DriveShared::inline_blocking`]). An object marked
//!   `protocore.native.thread_safe(obj)` is called right on the worker
//!   instead, in a copy of the consumer's context (`contextvars`) the drive
//!   takes once, on the loop's thread without waiting for the consumer
//!   ([`DriveShared::consumer_context`]); what such a method writes into a
//!   context variable does not reach the consumer. The copy belongs to the
//!   drive, so drives that call one object at once do not displace each
//!   other's.
//!
//! What the host raises comes back as [`PortError`] carrying the exception
//! object itself, so when the turn raises it again it is the same object
//! (`rt::host_error`).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};

use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::drive::CallCx;
use protocore::ports::{PortError, PortFuture, ready};
use pyo3::exceptions::{PyAttributeError, PyRuntimeError};
use pyo3::prelude::*;

use super::convert::{Args, FromHost};
use crate::rt::counters::SYNC_DIRECT_CALLS;
use crate::rt::drive::DriveShared;
use crate::rt::gil::py_try_enter;
use crate::rt::host_error::{HostError, port_error_from_py};
use crate::rt::runtime::on_runtime_thread;
use crate::rt::turn_task::in_turn_poll;

/// How the pin declares a method.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    /// `async def`.
    Async,
    /// `def`.
    Sync,
    /// A property or attribute, read with `getattr`.
    Attr,
    /// `def m(...) -> AsyncIterator[...]`: a sync call returning an async
    /// iterator (an async generator function in an implementation).
    Iter,
    /// `def m(...)` that the reference may also see as `async def` and
    /// awaits when the result is a coroutine (`stream_with_tools`).
    MaybeAsync,
}

impl Kind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Kind::Async => "async",
            Kind::Sync => "sync",
            Kind::Attr => "attr",
            Kind::Iter => "iter",
            Kind::MaybeAsync => "maybe_async",
        }
    }
}

/// One call an adapter makes.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Shape {
    /// The qualified name of the Protocol (or ABC) of the pin.
    pub(crate) protocol: &'static str,
    pub(crate) method: &'static str,
    pub(crate) kind: Kind,
    /// Positional arguments, in order, by the pin's parameter names.
    pub(crate) pos: &'static [&'static str],
    /// Keyword arguments the adapter may pass.
    pub(crate) kw: &'static [&'static str],
}

/// A shape, declared next to the adapter that uses it.
macro_rules! shape {
    ($proto:literal, $method:literal, $kind:ident, [$($p:literal),*], [$($k:literal),*]) => {
        $crate::compat::host::Shape {
            protocol: $proto,
            method: $method,
            kind: $crate::compat::host::Kind::$kind,
            pos: &[$($p),*],
            kw: &[$($k),*],
        }
    };
}
pub(crate) use shape;

/// The calls the adapters made, by path (the binding's tests read them).
pub(crate) static ASYNC_CALLS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SYNC_TRAMPOLINE_CALLS: AtomicU64 = AtomicU64::new(0);
pub(crate) static SYNC_THREAD_SAFE_CALLS: AtomicU64 = AtomicU64::new(0);

/// A Python object of the host behind a port.
#[derive(Clone)]
pub(crate) struct HostObj {
    obj: Arc<Py<PyAny>>,
    thread_safe: bool,
}

/// The name of the attribute `thread_safe(obj)` sets.
pub(crate) const THREAD_SAFE_ATTR: &str = "__protocore_thread_safe__";

/// Whether the host marked `obj` (or its class) thread-safe.
pub(crate) fn is_thread_safe(obj: &Bound<'_, PyAny>) -> bool {
    if let Ok(v) = obj.getattr(THREAD_SAFE_ATTR)
        && v.is_truthy().unwrap_or(false)
    {
        return true;
    }
    super::thread_safe::marked(obj)
}

impl HostObj {
    /// Wrap `obj`; whether it is thread-safe is read now.
    pub(crate) fn new(obj: &Bound<'_, PyAny>) -> Self {
        Self {
            // Noted in the engine whose ports are being built, for its
            // traversal by the collector (`crate::gc`).
            obj: crate::gc::host_ref(obj),
            thread_safe: is_thread_safe(obj),
        }
    }

    pub(crate) fn shared(&self) -> Arc<Py<PyAny>> {
        self.obj.clone()
    }

    fn make(
        obj: Arc<Py<PyAny>>,
        shape: &'static Shape,
        args: Args,
    ) -> impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static {
        move |py| {
            let target = obj.bind(py).getattr(shape.method)?;
            if shape.kind == Kind::Attr {
                return Ok(target.unbind());
            }
            let (pos, kw) = args.build(py)?;
            Ok(target.call(pos, kw.as_ref())?.unbind())
        }
    }

    fn convert<T: FromHost>(py: Python<'_>, value: Bound<'_, PyAny>) -> Result<T, PortError> {
        T::from_host(&value).map_err(|err| port_error_from_py(py, err))
    }

    /// An `async def` of the host, awaited in the consumer's task.
    pub(crate) fn call_async<T: FromHost>(
        &self,
        cx: &CallCx,
        shape: &'static Shape,
        args: Args,
    ) -> PortFuture<'static, T> {
        debug_assert!(matches!(shape.kind, Kind::Async | Kind::MaybeAsync));
        let Some(drive) = drive_of(cx) else {
            return ready(Err(no_drive(shape)));
        };
        ASYNC_CALLS.fetch_add(1, Ordering::Relaxed);
        Box::pin(drive.inline(
            Self::make(self.obj.clone(), shape, args),
            Self::convert::<T>,
        ))
    }

    /// `method = getattr(obj, name, None)` and, when the object has one,
    /// `await method(...)`, its value unread: `false` when it has none (the
    /// attribute is missing, or holds `None`), read at the moment of the
    /// call like every other lookup.
    pub(crate) fn call_async_if_present(
        &self,
        cx: &CallCx,
        shape: &'static Shape,
        args: Args,
    ) -> PortFuture<'static, bool> {
        debug_assert!(matches!(shape.kind, Kind::Async | Kind::MaybeAsync));
        let Some(drive) = drive_of(cx) else {
            return ready(Err(no_drive(shape)));
        };
        ASYNC_CALLS.fetch_add(1, Ordering::Relaxed);
        let obj = self.obj.clone();
        let absent = Arc::new(AtomicBool::new(false));
        let found_absent = absent.clone();
        Box::pin(drive.inline(
            move |py| {
                let target = match obj.bind(py).getattr(shape.method) {
                    Ok(target) if !target.is_none() => target,
                    Ok(_) => {
                        found_absent.store(true, Ordering::Release);
                        return Ok(py.None());
                    }
                    Err(err) if err.is_instance_of::<PyAttributeError>(py) => {
                        found_absent.store(true, Ordering::Release);
                        return Ok(py.None());
                    }
                    Err(err) => return Err(err),
                };
                let (pos, kw) = args.build(py)?;
                Ok(target.call(pos, kw.as_ref())?.unbind())
            },
            move |_py, _value| Ok(!absent.load(Ordering::Acquire)),
        ))
    }

    /// [`call_async`](Self::call_async), with `before` run on the loop's
    /// thread before the call is made and `after` once the coroutine
    /// returned, before its value is read.
    pub(crate) fn call_async_then<T: FromHost>(
        &self,
        cx: &CallCx,
        shape: &'static Shape,
        args: Args,
        before: impl FnOnce(Python<'_>) -> PyResult<()> + Send + 'static,
        after: impl FnOnce(Python<'_>) -> PyResult<()> + Send + 'static,
    ) -> PortFuture<'static, T> {
        debug_assert!(matches!(shape.kind, Kind::Async | Kind::MaybeAsync));
        let Some(drive) = drive_of(cx) else {
            return ready(Err(no_drive(shape)));
        };
        ASYNC_CALLS.fetch_add(1, Ordering::Relaxed);
        let make = Self::make(self.obj.clone(), shape, args);
        Box::pin(drive.inline(
            move |py| {
                before(py)?;
                make(py)
            },
            move |py, value| {
                after(py).map_err(|err| port_error_from_py(py, err))?;
                Self::convert::<T>(py, value)
            },
        ))
    }

    /// [`call_async_then`](Self::call_async_then) under
    /// `asyncio.wait_for(..., timeout_seconds)`: the host's loop times the
    /// call.
    pub(crate) fn call_async_within_then<T: FromHost>(
        &self,
        cx: &CallCx,
        shape: &'static Shape,
        args: Args,
        timeout_seconds: f64,
        before: impl FnOnce(Python<'_>) -> PyResult<()> + Send + 'static,
        after: impl FnOnce(Python<'_>) -> PyResult<()> + Send + 'static,
    ) -> PortFuture<'static, T> {
        debug_assert!(matches!(shape.kind, Kind::Async | Kind::MaybeAsync));
        let Some(drive) = drive_of(cx) else {
            return ready(Err(no_drive(shape)));
        };
        ASYNC_CALLS.fetch_add(1, Ordering::Relaxed);
        let make = Self::make(self.obj.clone(), shape, args);
        Box::pin(drive.inline(
            move |py| {
                before(py)?;
                let call = make(py)?;
                Ok(py
                    .import("asyncio")?
                    .getattr("wait_for")?
                    .call1((call, timeout_seconds))?
                    .unbind())
            },
            move |py, value| {
                after(py).map_err(|err| port_error_from_py(py, err))?;
                Self::convert::<T>(py, value)
            },
        ))
    }

    /// An `async def` of the host run as a separate host task, made in the
    /// consumer's context, where the reference makes one
    /// (`ensure_future(...)`); interrupting it is `task.cancel()`.
    pub(crate) fn call_task<T: FromHost>(
        &self,
        cx: &CallCx,
        shape: &'static Shape,
        args: Args,
    ) -> PortFuture<'static, T> {
        debug_assert!(shape.kind == Kind::Async);
        let Some(drive) = drive_of(cx) else {
            return ready(Err(no_drive(shape)));
        };
        ASYNC_CALLS.fetch_add(1, Ordering::Relaxed);
        Box::pin(drive.spawn_host(
            Self::make(self.obj.clone(), shape, args),
            Self::convert::<T>,
        ))
    }

    /// A `def` (or a property) of the host.
    pub(crate) fn call_sync<T: FromHost>(
        &self,
        cx: &CallCx,
        shape: &'static Shape,
        args: Args,
    ) -> Result<T, PortError> {
        debug_assert!(matches!(shape.kind, Kind::Sync | Kind::Attr | Kind::Iter));
        let make = Self::make(self.obj.clone(), shape, args);
        let drive = drive_of(cx);
        // The turn is polled on a worker, or by its consumer on the loop's
        // thread: a call of the turn either way. Any other thread is a host
        // thread calling native code itself.
        let in_turn = on_runtime_thread() || in_turn_poll();
        if self.thread_safe
            && in_turn
            && let Some(drive) = drive
        {
            return self.call_direct(drive, make);
        }
        match drive {
            Some(drive) => {
                if in_turn {
                    SYNC_TRAMPOLINE_CALLS.fetch_add(1, Ordering::Relaxed);
                }
                drive.inline_blocking(make, Self::convert::<T>)
            }
            // A drive of a Rust host: the call is made on this thread.
            None => py_try_enter(|py| match make(py) {
                Ok(v) => Self::convert::<T>(py, v.into_bound(py)),
                Err(err) => Err(port_error_from_py(py, err)),
            })
            .map_err(HostError::into_port)?,
        }
    }

    /// A sync method of a `thread_safe` object, on the thread that polls the
    /// turn (a worker, or the loop's thread when the consumer polls), in a
    /// copy of the consumer's context.
    fn call_direct<T: FromHost>(
        &self,
        drive: &DriveShared,
        make: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static,
    ) -> Result<T, PortError> {
        let context = drive.consumer_context()?;
        SYNC_DIRECT_CALLS.bump();
        SYNC_THREAD_SAFE_CALLS.fetch_add(1, Ordering::Relaxed);
        py_try_enter(move |py| {
            // Each call in its own copy: two branches of a batch calling at
            // once would otherwise enter one context from two threads.
            let run = || -> PyResult<Py<PyAny>> {
                let copy = crate::rt::drive::CopyContext::copy(&*context, py)?;
                let thunk = pyo3::types::PyCFunction::new_closure(py, None, None, {
                    let cell = LevelLock::new(Level::Cell, Some(make));
                    move |args: &Bound<'_, pyo3::types::PyTuple>, _kw| {
                        let py = args.py();
                        let make = cell
                            .with(Option::take)
                            .ok_or_else(|| PyRuntimeError::new_err("called twice"))?;
                        make(py)
                    }
                })?;
                Ok(copy.call_method1("run", (thunk,))?.unbind())
            };
            let made = run();
            // Before the turn reads on: what the object's code changed in
            // place.
            drive.after_host(py);
            match made {
                Ok(v) => Self::convert::<T>(py, v.into_bound(py)),
                Err(err) => Err(port_error_from_py(py, err)),
            }
        })
        .map_err(HostError::into_port)?
    }
}

/// The binding's drive behind `cx`, when the turn runs for a Python host.
pub(crate) fn drive_of(cx: &CallCx) -> Option<&DriveShared> {
    cx.host()?.downcast_ref::<DriveShared>()
}

fn no_drive(shape: &Shape) -> PortError {
    PortError::exception(
        [
            "builtins.RuntimeError",
            "builtins.Exception",
            "builtins.BaseException",
        ],
        format!(
            "{}.{} of a Python object is awaited only in a drive of the binding",
            shape.protocol.rsplit('.').next().unwrap_or(shape.protocol),
            shape.method
        ),
    )
}
