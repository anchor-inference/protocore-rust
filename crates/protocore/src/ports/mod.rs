// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The traits a turn calls its collaborators through. No upstream module: each
//! method names the Protocol of the pinned revision it mirrors, as
//! `file:line` of `protocore/`.
//!
//! # The rules every port keeps
//!
//! **A witness of "no lock held".** Every method takes `cx: &CallCx`
//! ([`drive::CallCx`]). The engine's state is reached only through a closure
//! that borrows the drive's `CallCx` mutably, so a port cannot be called
//! while the state is locked: the call does not compile. The returned future
//! never borrows `cx`.
//!
//! **Sync stays sync, async stays async** — as the reference declares the
//! method. A sync method (`render`, `get`, `count_tokens`, `evaluate`,
//! `classify_error_text`, …) returns its value; an object of the host behind
//! it may block the calling thread until the host's event loop has run the
//! call in the drive's consumer task (the trampoline of the binding). It is
//! never called with a native lock held ([`crate::exec::lock`]) and never on
//! the thread of the host's loop.
//!
//! **An async method returns a [`PortFuture`]**: a future that can be
//! cancelled *and awaited* ([`crate::exec::cancel::Interruptible`]). The turn
//! awaits it with `exec::cancel::cancellable_task`, `exec::timeout::timeout_task`
//! or `exec::join::*`; a host task is then cancelled and awaited the way
//! asyncio does, and a native one is dropped. Dropping a `PortFuture` that has
//! not finished anywhere else is a programming error (the binding asserts it
//! in debug builds and cancels without waiting in release).
//!
//! **Errors are the host's exceptions**: [`PortError`] keeps the class chain,
//! the message and the original object, so an exception crosses the turn and
//! comes back to the host as the same object.

pub mod background;
pub mod contract;
pub mod drive;
pub mod engine_view;
pub mod history;
pub mod hooks;
pub mod llm;
pub mod mcp;
pub mod policy;
pub mod prompts;
pub mod snapshot;
pub mod stores;
pub mod tools;

use std::any::Any;
use std::fmt;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use crate::exec::cancel::{Interruptible, IsCancelled};

pub use drive::{
    CallCx, CancelEventPort, DriveId, DriveKeeper, DriveScope, NativeDrive, PortsRef, TurnScope,
};

/// An object of the host carried through the crate untouched: a Python
/// object in the binding, anything a Rust host likes. The crate never looks
/// inside; it hands it back to whoever gave it.
#[derive(Clone)]
pub struct HostValue(Arc<dyn Any + Send + Sync>);

impl HostValue {
    /// A host value holding `value`.
    pub fn new<T: Any + Send + Sync>(value: T) -> Self {
        Self(Arc::new(value))
    }

    /// A host value of an object already shared.
    pub fn from_arc(value: Arc<dyn Any + Send + Sync>) -> Self {
        Self(value)
    }

    /// The object, when it is a `T`.
    pub fn downcast_ref<T: Any>(&self) -> Option<&T> {
        self.0.downcast_ref()
    }

    /// The shared object.
    pub fn as_arc(&self) -> &Arc<dyn Any + Send + Sync> {
        &self.0
    }

    /// The same object (`is`), not an equal one.
    pub fn ptr_eq(&self, other: &HostValue) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }
}

impl fmt::Debug for HostValue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "HostValue({:p})", Arc::as_ptr(&self.0))
    }
}

/// An exception: its class chain, its message and, when the host raised it,
/// the object itself.
#[derive(Clone, Debug)]
pub struct Raised {
    /// Qualified names of the class and its bases, most derived first
    /// (`type(exc).__mro__` without `object`), e.g.
    /// `["builtins.TimeoutError", "builtins.OSError", "builtins.Exception",
    /// "builtins.BaseException"]`.
    classes: Arc<[Box<str>]>,
    message: Arc<str>,
    origin: Option<HostValue>,
    /// What the host's object carries, read off it where it was raised
    /// (the binding reads a provider error's attributes on the loop's
    /// thread), for native code that must not touch the host's object.
    native: Option<Arc<dyn std::any::Any + Send + Sync>>,
}

impl Raised {
    /// An exception of the class chain `classes` (the class first, then its bases) and `message`.
    pub fn new<I, S>(classes: I, message: impl Into<Arc<str>>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<Box<str>>,
    {
        Self {
            classes: classes.into_iter().map(Into::into).collect(),
            message: message.into(),
            origin: None,
            native: None,
        }
    }

    /// Attach a native reading of the exception (see [`Raised::native`]).
    pub fn with_native(mut self, native: Arc<dyn std::any::Any + Send + Sync>) -> Self {
        self.native = Some(native);
        self
    }

    /// The native reading attached with [`Raised::with_native`], if any.
    pub fn native(&self) -> Option<&(dyn std::any::Any + Send + Sync)> {
        self.native.as_deref()
    }

    /// The exception object the host raised, to raise again as itself.
    pub fn with_origin(mut self, origin: HostValue) -> Self {
        self.origin = Some(origin);
        self
    }

    /// `isinstance(exc, cls)` by the qualified name of `cls`.
    pub fn is_instance(&self, qualname: &str) -> bool {
        self.classes.iter().any(|c| &**c == qualname)
    }

    /// The qualified name of the exception's own class.
    pub fn class(&self) -> &str {
        self.classes.first().map_or("builtins.Exception", |c| c)
    }

    /// The class chain, the exception's own class first.
    pub fn classes(&self) -> &[Box<str>] {
        &self.classes
    }

    /// The message.
    pub fn message(&self) -> &str {
        &self.message
    }

    /// The host's own exception object, when the host raised it.
    pub fn origin(&self) -> Option<&HostValue> {
        self.origin.as_ref()
    }
}

impl fmt::Display for Raised {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let class = self.class();
        let short = class.rsplit('.').next().unwrap_or(class);
        if self.message.is_empty() {
            f.write_str(short)
        } else {
            write!(f, "{short}: {}", self.message)
        }
    }
}

/// The class chain of `asyncio.CancelledError`.
pub const CANCELLED_ERROR: &[&str] = &[
    "asyncio.exceptions.CancelledError",
    "builtins.BaseException",
];

/// What a port call raised.
///
/// The variants follow how the reference catches: `except Exception` takes
/// [`Exception`](PortError::Exception) only; a cancellation
/// (`asyncio.CancelledError` and its subclasses) and the other
/// `BaseException`s (`KeyboardInterrupt`, `SystemExit`, `GeneratorExit`) pass
/// through it.
#[derive(Clone, Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PortError {
    /// `asyncio.CancelledError` or a subclass of it.
    #[error("{0}")]
    Cancelled(Raised),
    /// A subclass of `Exception`.
    #[error("{0}")]
    Exception(Raised),
    /// Another `BaseException` (`KeyboardInterrupt`, `SystemExit`, …).
    #[error("{0}")]
    Base(Raised),
}

impl PortError {
    /// A plain `CancelledError` raised by the crate.
    pub fn cancelled() -> Self {
        PortError::Cancelled(Raised::new(CANCELLED_ERROR.iter().copied(), ""))
    }

    /// An `Exception` of the given class chain raised by the crate.
    pub fn exception<I, S>(classes: I, message: impl Into<Arc<str>>) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<Box<str>>,
    {
        PortError::Exception(Raised::new(classes, message))
    }

    /// The exception, whichever way it is caught.
    pub fn raised(&self) -> &Raised {
        match self {
            PortError::Cancelled(r) | PortError::Exception(r) | PortError::Base(r) => r,
        }
    }

    /// `isinstance(exc, cls)` by qualified name.
    pub fn is_instance(&self, qualname: &str) -> bool {
        self.raised().is_instance(qualname)
    }

    /// Whether this is the wheel's `UnbuiltError`: a part of the core not
    /// translated yet, not a failure of the host.
    pub fn is_unbuilt(&self) -> bool {
        self.is_instance(UNBUILT_ERROR)
    }

    /// `except Exception` of the reference, as the crate takes it: `Ok`
    /// with the error when the reference's handler catches it, `Err` with it
    /// when it goes on - a cancellation, another `BaseException`, and an
    /// `UnbuiltError`, which no handler of the reference ever sees (there the
    /// part is built), so swallowing it would read a missing part as a host
    /// that failed and answer what the reference does not.
    pub fn swallow_unless_unbuilt(self) -> Result<PortError, PortError> {
        match self {
            PortError::Exception(_) if !self.is_unbuilt() => Ok(self),
            other => Err(other),
        }
    }
}

/// The qualified name of the wheel's `UnbuiltError`.
pub const UNBUILT_ERROR: &str = "protocore._rs.UnbuiltError";

impl IsCancelled for PortError {
    fn is_cancelled(&self) -> bool {
        matches!(self, PortError::Cancelled(_))
    }
}

/// The future of an async port method: awaited to its end, cancelled with
/// [`Interruptible::interrupt`] and then awaited too.
pub type PortFuture<'a, T> = Pin<Box<dyn Interruptible<Output = Result<T, PortError>> + Send + 'a>>;

impl<T: Interruptible + ?Sized> Interruptible for Pin<Box<T>>
where
    T::Output: crate::exec::cancel::CancelOutcome,
{
    fn interrupt(self: Pin<&mut Self>) {
        self.get_mut().as_mut().interrupt();
    }
}

/// A native async port call: interrupting drops the work, and the call then
/// ends with a plain `CancelledError`.
pub fn native<'a, T, F>(work: F) -> PortFuture<'a, T>
where
    F: Future<Output = Result<T, PortError>> + Send + 'a,
    T: 'a,
{
    Box::pin(NativeCall {
        work: Some(Box::pin(work)),
    })
}

/// A port call that is already done.
pub fn ready<'a, T: Send + 'a>(value: Result<T, PortError>) -> PortFuture<'a, T> {
    native(std::future::ready(value))
}

type NativeWork<'a, T> = Pin<Box<dyn Future<Output = Result<T, PortError>> + Send + 'a>>;

struct NativeCall<'a, T> {
    work: Option<NativeWork<'a, T>>,
}

impl<T> Future for NativeCall<'_, T> {
    type Output = Result<T, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.work.as_mut() {
            None => Poll::Ready(Err(PortError::cancelled())),
            Some(work) => {
                let out = work.as_mut().poll(cx);
                if out.is_ready() {
                    self.work = None;
                }
                out
            }
        }
    }
}

impl<T> Interruptible for NativeCall<'_, T> {
    fn interrupt(mut self: Pin<&mut Self>) {
        self.work = None;
    }
}

/// Every port of an engine: the collaborators the constructor of the
/// reference's `QueryEngine` takes (`runtime/query_engine.py:1130-1147`) and
/// the policies it keeps as an attribute (`:1202`). The engine keeps it in an
/// `ArcSwap`; assigning a port replaces it there, and the turn reads the port
/// at the point of each call, as the reference reads `self.llm`.
#[derive(Clone)]
#[non_exhaustive]
pub struct Ports {
    /// The model.
    pub llm: Arc<dyn llm::LlmProvider>,
    /// The tools.
    pub tools: Arc<dyn tools::ToolRegistry>,
    /// Where the turn's durable events go.
    pub events: Arc<dyn drive::EventStream>,
    /// The hooks.
    pub hooks: Arc<dyn hooks::HookManager>,
    /// The skills.
    pub skills: Arc<dyn stores::SkillStore>,
    /// Where large values are stored.
    pub blobs: Arc<dyn stores::BlobStore>,
    /// The model that writes compaction summaries; `None` is the turn's model.
    pub compaction_provider: Option<Arc<dyn llm::LlmProvider>>,
    /// The chain of fallback providers, when the host gives one.
    pub provider_chain: Option<Arc<dyn llm::ProviderChain>>,
    /// Where background work runs, when the host gives one.
    pub background_pool: Option<Arc<dyn background::BackgroundTaskPool>>,
    /// The lifecycle middleware, when the host gives one.
    pub lifecycle_hooks: Option<Arc<dyn hooks::LifecycleRegistry>>,
    /// The tool safety policies the permission gate consults, in order.
    pub tool_safety_policies: Arc<[Arc<dyn tools::ToolSafetyPolicy>]>,
    /// Whether the host passed no policies at all
    /// (`tool_safety_policies=None`, `runtime/query_engine.py:1184`): the
    /// permission gate then runs the core's default policies, and
    /// `tool_safety_policies` is empty. `false` with an empty list is a
    /// host that passed an empty sequence: no policies.
    pub tool_safety_policies_default: bool,
    /// The summariser ladder of session compaction, in order.
    pub compaction_providers: Arc<[llm::Summariser]>,
    /// Where tool outcomes are recorded for replay, when the host gives one.
    pub tool_outcome_store: Option<Arc<dyn tools::ToolOutcomeStore>>,
    /// The turn policies the host adds to the core's.
    pub turn_policies: Arc<[Arc<dyn policy::TurnPolicy>]>,
    /// `engine._tool_dispatcher` when the host put a `ToolDispatcher` there
    /// (`runtime/query.py:13582`): the dispatches of the turn go through it.
    pub tool_dispatcher: Option<Arc<dyn crate::runtime::tool_dispatch::HostToolDispatcher>>,
}

impl Ports {
    /// The six ports the reference requires; the optional ones start empty.
    pub fn new(
        llm: Arc<dyn llm::LlmProvider>,
        tools: Arc<dyn tools::ToolRegistry>,
        events: Arc<dyn drive::EventStream>,
        hooks: Arc<dyn hooks::HookManager>,
        skills: Arc<dyn stores::SkillStore>,
        blobs: Arc<dyn stores::BlobStore>,
    ) -> Self {
        Self {
            llm,
            tools,
            events,
            hooks,
            skills,
            blobs,
            compaction_provider: None,
            provider_chain: None,
            background_pool: None,
            lifecycle_hooks: None,
            tool_safety_policies: Arc::from(Vec::new()),
            tool_safety_policies_default: true,
            compaction_providers: Arc::from(Vec::new()),
            tool_outcome_store: None,
            turn_policies: Arc::from(Vec::new()),
            tool_dispatcher: None,
        }
    }

    /// A copy with `llm` replaced (`engine.llm = …`).
    pub fn with_llm(&self, llm: Arc<dyn llm::LlmProvider>) -> Self {
        Self {
            llm,
            ..self.clone()
        }
    }
}
