// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/hooks/manager.py @ 0e80b0c: the in-process
//! implementation of the lifecycle contract.
//!
//! Four properties the loop relies on, as in the reference:
//!
//! * **order** - `priority` ascending, then registration order;
//! * **timeout** - per registration, in seconds; an overrun is treated
//!   exactly as a raise (`"timed out"`);
//! * **exception policy** - `decide` / `transform` / `around` fail closed (a
//!   raise, an overrun or an unreadable answer is a `deny` naming the owner),
//!   `observe` / `notify` fail isolated (logged and recorded, nothing else
//!   changes);
//! * **cancellation** - a [`PortError::Cancelled`] is never made a verdict:
//!   it propagates (`manager.py:175`, `:289`).
//!
//! # What a handler answers
//!
//! A handler returns a [`HostValue`]. The manager reads it as the reference's
//! `_read_decision` reads a Python value: a [`HandlerAnswer`] (what a host
//! adapter puts there), or one of [`LifecycleDecision`], [`LifecycleVerdict`],
//! `String`, a JSON object (`Map<String, Value>`) or `()` (no opinion). Any
//! other value is unreadable, as an object of type `object`.
//!
//! # Timeouts
//!
//! A registration's `timeout_s` is applied by the manager with its
//! [`Timer`] (`asyncio.wait_for`; the native future is dropped when the
//! time is up). A host whose handlers run on its own event loop registers
//! them with [`HookManager::register_host`]: the handler then applies the
//! timeout itself, where the reference applies it - around the awaitable the
//! handler returned (`manager.py:356-359`).
//!
//! # `next` and the errors behind it
//!
//! The port's [`AroundNext`] fails with a [`LifecycleFailure`], which cannot
//! carry the exception the work raised. The reference lets that exception
//! travel through every `await next_(ctx)` as itself - a cancellation in
//! particular, which must not become a denial. So an implementation of
//! `AroundNext` that fails reports the real error with [`raise_through_next`]
//! before it returns, and whoever awaits an `AroundNext` gets it back with
//! [`capture_next_error`]. The manager does both: the `next` it hands an
//! around handler, and the work it wraps, carry the real error, and a host's
//! adapter (the binding's) awaits `next` through [`capture_next_error`] to
//! raise the very object. A native handler that awaits `next` without the
//! capture sees only the failure, and if it then fails, its own error is
//! what the manager reads.

use std::cell::RefCell;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};
use std::time::Duration;

use futures::future::BoxFuture;
use indexmap::IndexMap;
use serde_json::{Map, Value};

use crate::contracts::middleware::{
    ANY_SCOPE, DEFAULT_REGISTRATION_PRIORITY, LifecycleContext, LifecycleDecision,
    LifecycleDisposer, LifecycleFailure, LifecycleOutcome, LifecycleRegistration, LifecycleVerdict,
    RegistrationKind,
};
use crate::contracts::types::HookEvent;
use crate::exec::clock::{Timer, TokioTimer};
use crate::exec::lock::{Level, LevelLock};
use crate::exec::timeout::timeout;
use crate::ports::drive::CallCx;
use crate::ports::hooks::{AroundNext, Disposer, Handler, LifecycleRegistry, RegisterArgs};
use crate::ports::{HostValue, PortError, PortFuture};

/// The logger of the reference module.
const LOGGER: &str = "protocore.hooks.manager";

/// The class chain of `TimeoutError`, which an overrun raises.
pub const TIMEOUT_ERROR: &[&str] = &[
    "builtins.TimeoutError",
    "builtins.OSError",
    "builtins.Exception",
    "builtins.BaseException",
];

/// The class chain of `TypeError` (a handler of the wrong shape).
const TYPE_ERROR: &[&str] = &[
    "builtins.TypeError",
    "builtins.Exception",
    "builtins.BaseException",
];

/// The class chain of the error the manager raises in place of a failed
/// `next` whose implementation reported no error of its own.
pub const NEXT_FAILED: &[&str] = &[
    "builtins.RuntimeError",
    "builtins.Exception",
    "builtins.BaseException",
];

/// A handler's return value as a host reads it (`_read_decision`'s cases).
#[derive(Clone, Debug, PartialEq)]
#[non_exhaustive]
pub enum HandlerAnswer {
    /// `None`.
    Nothing,
    /// A `LifecycleDecision`.
    Decision(LifecycleDecision),
    /// A bare `LifecycleVerdict`.
    Verdict(LifecycleVerdict),
    /// A `str` (or a subclass: `type_name` is its class's name).
    Text {
        /// The string.
        value: String,
        /// The name of its class.
        type_name: String,
    },
    /// A `Mapping`, already a JSON object.
    Mapping {
        /// The mapping.
        map: Map<String, Value>,
        /// The name of its class.
        type_name: String,
    },
    /// Anything else, by the name of its type.
    Other {
        /// The name of the value's class.
        type_name: String,
    },
}

impl HandlerAnswer {
    /// Read a handler's [`HostValue`].
    pub fn of(value: &HostValue) -> HandlerAnswer {
        if let Some(answer) = value.downcast_ref::<HandlerAnswer>() {
            return answer.clone();
        }
        if value.downcast_ref::<()>().is_some() {
            return HandlerAnswer::Nothing;
        }
        if let Some(decision) = value.downcast_ref::<LifecycleDecision>() {
            return HandlerAnswer::Decision(decision.clone());
        }
        if let Some(verdict) = value.downcast_ref::<LifecycleVerdict>() {
            return HandlerAnswer::Verdict(*verdict);
        }
        if let Some(text) = value.downcast_ref::<String>() {
            return HandlerAnswer::Text {
                value: text.clone(),
                type_name: "str".into(),
            };
        }
        if let Some(text) = value.downcast_ref::<&'static str>() {
            return HandlerAnswer::Text {
                value: (*text).to_string(),
                type_name: "str".into(),
            };
        }
        if let Some(map) = value.downcast_ref::<Map<String, Value>>() {
            return HandlerAnswer::Mapping {
                map: map.clone(),
                type_name: "dict".into(),
            };
        }
        HandlerAnswer::Other {
            type_name: "object".into(),
        }
    }

    /// `type(raw).__name__`.
    pub fn type_name(&self) -> &str {
        match self {
            HandlerAnswer::Nothing => "NoneType",
            HandlerAnswer::Decision(_) => "LifecycleDecision",
            HandlerAnswer::Verdict(_) => "LifecycleVerdict",
            HandlerAnswer::Text { type_name, .. }
            | HandlerAnswer::Mapping { type_name, .. }
            | HandlerAnswer::Other { type_name } => type_name,
        }
    }
}

/// `_read_decision`: the decision a handler's answer is, or `None` when it
/// is unreadable.
pub fn read_decision(kind: RegistrationKind, raw: &HandlerAnswer) -> Option<LifecycleDecision> {
    match raw {
        HandlerAnswer::Nothing => Some(LifecycleDecision::default()),
        HandlerAnswer::Decision(decision) => Some(decision.clone()),
        HandlerAnswer::Verdict(verdict) => Some(LifecycleDecision {
            verdict: *verdict,
            ..LifecycleDecision::default()
        }),
        HandlerAnswer::Text { value, .. } => {
            value
                .parse::<LifecycleVerdict>()
                .ok()
                .map(|verdict| LifecycleDecision {
                    verdict,
                    ..LifecycleDecision::default()
                })
        }
        HandlerAnswer::Mapping { map, .. } if kind == RegistrationKind::Transform => {
            Some(LifecycleDecision {
                replacement: Some(map.clone()),
                ..LifecycleDecision::default()
            })
        }
        HandlerAnswer::Mapping { .. } | HandlerAnswer::Other { .. } => None,
    }
}

/// `type(exc).__name__`.
fn short_class(err: &PortError) -> &str {
    let class = err.raised().class();
    class.rsplit('.').next().unwrap_or(class)
}

/// `_failure`: the record of a registration that raised or overran.
pub fn failure(registration: &LifecycleRegistration, err: &PortError) -> LifecycleFailure {
    let kind_of_error = if err.is_instance("builtins.TimeoutError") {
        "timed out".to_string()
    } else {
        format!("{}: {}", short_class(err), err.raised().message())
    };
    LifecycleFailure {
        owner: registration.owner.clone(),
        point: registration.point,
        kind: registration.kind,
        error: format!("{}: {kind_of_error}", registration.owner),
        isolated: !registration.fail_closed(),
    }
}

/// `_unreadable`: the record of a registration whose answer is no decision.
pub fn unreadable(registration: &LifecycleRegistration, raw: &HandlerAnswer) -> LifecycleFailure {
    LifecycleFailure {
        owner: registration.owner.clone(),
        point: registration.point,
        kind: registration.kind,
        error: format!(
            "{}: {} handler returned {}, which is not a decision",
            registration.owner,
            registration.kind.as_str(),
            raw.type_name()
        ),
        isolated: false,
    }
}

/// `point_payload_unchanged`: the empty-chain answer.
pub fn point_payload_unchanged(context: &LifecycleContext) -> Map<String, Value> {
    context.payload.clone()
}

/// `refuse_lifecycle_when_disabled`: the message of the `ValueError` when the
/// seam is reached with its switch off.
pub fn refuse_lifecycle_when_disabled(enabled: bool) -> Result<(), &'static str> {
    if enabled {
        Ok(())
    } else {
        Err("lifecycle_hooks_disabled")
    }
}

/// The message of the `ValueError` `register` raises without an owner.
pub const REGISTRATION_REQUIRES_OWNER: &str = "registration_requires_owner";

// --- the error behind a failed `next` --------------------------------------

thread_local! {
    /// The slot of the innermost [`capture_next_error`] being polled.
    static NEXT_ERROR: RefCell<Option<Arc<LevelLock<Option<PortError>>>>> = const { RefCell::new(None) };
}

/// Report the error an [`AroundNext`] fails with, for the
/// [`capture_next_error`] that awaits it; returns the failure to fail with.
/// Called while the `next` future is polled (when it completes).
pub fn raise_through_next(point: HookEvent, err: PortError) -> LifecycleFailure {
    let failure = LifecycleFailure {
        owner: String::new(),
        point,
        kind: RegistrationKind::Around,
        error: err.to_string(),
        isolated: false,
    };
    NEXT_ERROR.with(|slot| {
        if let Some(slot) = slot.borrow().as_ref() {
            slot.with(|s| *s = Some(err));
        }
    });
    failure
}

/// Await an [`AroundNext`]'s future and get, beside its result, the error its
/// implementation reported with [`raise_through_next`].
pub fn capture_next_error<F>(fut: F) -> CaptureNext<F>
where
    F: Future<Output = Result<Value, LifecycleFailure>>,
{
    CaptureNext {
        fut: Box::pin(fut),
        slot: Arc::new(LevelLock::new(Level::Cell, None)),
    }
}

/// The future of [`capture_next_error`].
pub struct CaptureNext<F> {
    fut: Pin<Box<F>>,
    slot: Arc<LevelLock<Option<PortError>>>,
}

impl<F> Future for CaptureNext<F>
where
    F: Future<Output = Result<Value, LifecycleFailure>>,
{
    type Output = Result<Value, (LifecycleFailure, Option<PortError>)>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        let slot = self.slot.clone();
        let outer = NEXT_ERROR.with(|s| s.replace(Some(slot.clone())));
        let polled = self.fut.as_mut().poll(cx);
        NEXT_ERROR.with(|s| *s.borrow_mut() = outer);
        match polled {
            Poll::Pending => Poll::Pending,
            Poll::Ready(Ok(value)) => Poll::Ready(Ok(value)),
            Poll::Ready(Err(failure)) => Poll::Ready(Err((failure, slot.with(Option::take)))),
        }
    }
}

/// Await `next(ctx)` and make its failure the error it stands for.
async fn await_next(next: &AroundNext, ctx: LifecycleContext) -> Result<Value, PortError> {
    match capture_next_error(next(ctx)).await {
        Ok(value) => Ok(value),
        Err((_, Some(err))) => Err(err),
        Err((failure, None)) => Err(PortError::exception(
            NEXT_FAILED.iter().copied(),
            failure.error,
        )),
    }
}

// --- the registry ------------------------------------------------------------

#[derive(Clone)]
struct Entry {
    registration: LifecycleRegistration,
    /// The handler applies its timeout itself (a host's handler).
    host_timeout: bool,
}

#[derive(Default)]
struct State {
    by_point: IndexMap<HookEvent, Vec<Entry>>,
    seq: i64,
}

/// The core's lifecycle registry and dispatcher.
///
/// Register with [`register`](Self::register), which hands back an idempotent
/// disposer; dispatch a coordinate with [`dispatch`](Self::dispatch), or wrap
/// real work in the `around` chain with [`around`](Self::around).
#[derive(Clone)]
pub struct HookManager {
    state: Arc<LevelLock<State>>,
    timer: Arc<dyn Timer>,
}

impl Default for HookManager {
    fn default() -> Self {
        Self::new()
    }
}

impl std::fmt::Debug for HookManager {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("HookManager")
            .field("registrations", &self.registrations(None).len())
            .finish()
    }
}

fn timeout_of(seconds: f64) -> Option<Duration> {
    if seconds.is_nan() || seconds <= 0.0 {
        Some(Duration::ZERO)
    } else {
        Duration::try_from_secs_f64(seconds).ok()
    }
}

impl HookManager {
    /// A registry whose timeouts run on tokio's clock.
    pub fn new() -> Self {
        Self::with_timer(Arc::new(TokioTimer::new()))
    }

    /// A registry whose timeouts run on `timer`.
    pub fn with_timer(timer: Arc<dyn Timer>) -> Self {
        Self {
            state: Arc::new(LevelLock::with_default(Level::Cell)),
            timer,
        }
    }

    /// Place `handler` on `point` and return the disposer that lifts it.
    /// `Err` is the message of the reference's `ValueError` (no owner).
    pub fn register(
        &self,
        point: HookEvent,
        kind: RegistrationKind,
        handler: Handler,
        args: RegisterArgs,
    ) -> Result<LifecycleDisposer, &'static str> {
        self.place(point, kind, handler, args, false)
            .map(|registration| self.disposer(&registration))
    }

    /// [`register`](Self::register) for a handler that applies
    /// `timeout_s` itself; returns the registration (its `seq` names it for
    /// [`remove`](Self::remove)).
    pub fn register_host(
        &self,
        point: HookEvent,
        kind: RegistrationKind,
        handler: Handler,
        args: RegisterArgs,
    ) -> Result<LifecycleRegistration, &'static str> {
        self.place(point, kind, handler, args, true)
    }

    fn place(
        &self,
        point: HookEvent,
        kind: RegistrationKind,
        handler: Handler,
        args: RegisterArgs,
        host_timeout: bool,
    ) -> Result<LifecycleRegistration, &'static str> {
        if args.owner.is_empty() {
            return Err(REGISTRATION_REQUIRES_OWNER);
        }
        Ok(self.state.with(|state| {
            let registration = LifecycleRegistration {
                point,
                kind,
                owner: args.owner,
                handler,
                scope: args.scope.unwrap_or(ANY_SCOPE),
                priority: args.priority.unwrap_or(DEFAULT_REGISTRATION_PRIORITY),
                timeout_s: args.timeout_s.unwrap_or(None),
                seq: state.seq,
            };
            state.seq += 1;
            let bucket = state.by_point.entry(point).or_default();
            bucket.push(Entry {
                registration: registration.clone(),
                host_timeout,
            });
            bucket.sort_by_key(|e| (e.registration.priority, e.registration.seq));
            registration
        }))
    }

    fn disposer(&self, registration: &LifecycleRegistration) -> LifecycleDisposer {
        let manager = self.clone();
        let (point, seq) = (registration.point, registration.seq);
        LifecycleDisposer::new(
            move || manager.remove(point, seq),
            registration.owner.clone(),
            point,
        )
    }

    /// Lift the registration `seq` of `point` (what a disposer does).
    pub fn remove(&self, point: HookEvent, seq: i64) -> bool {
        self.state.with(|state| {
            let Some(live) = state.by_point.get_mut(&point) else {
                return false;
            };
            if live.is_empty() {
                return false;
            }
            let Some(index) = live.iter().position(|e| e.registration.seq == seq) else {
                return false;
            };
            live.remove(index);
            if live.is_empty() {
                state.by_point.shift_remove(&point);
            }
            true
        })
    }

    /// Drop every registration made by `owner`; how many went.
    pub fn dispose_owner(&self, owner: &str) -> usize {
        self.state.with(|state| {
            let mut removed = 0;
            state.by_point.retain(|_, live| {
                let before = live.len();
                live.retain(|e| e.registration.owner != owner);
                removed += before - live.len();
                !live.is_empty()
            });
            removed
        })
    }

    /// Live registrations in dispatch order (all points, or just one).
    pub fn registrations(&self, point: Option<&HookEvent>) -> Vec<LifecycleRegistration> {
        self.state.with(|state| match point {
            Some(point) => state
                .by_point
                .get(point)
                .map(|live| live.iter().map(|e| e.registration.clone()).collect())
                .unwrap_or_default(),
            None => {
                let mut everything: Vec<LifecycleRegistration> = state
                    .by_point
                    .values()
                    .flat_map(|live| live.iter().map(|e| e.registration.clone()))
                    .collect();
                everything.sort_by(|a, b| {
                    (a.point.as_str(), a.priority, a.seq).cmp(&(
                        b.point.as_str(),
                        b.priority,
                        b.seq,
                    ))
                });
                everything
            }
        })
    }

    /// Coordinates that currently carry at least one registration.
    pub fn points(&self) -> Vec<HookEvent> {
        let mut points: Vec<HookEvent> = self
            .state
            .with(|state| state.by_point.keys().copied().collect());
        points.sort_by_key(|p| p.as_str());
        points
    }

    /// Every owner holding a live registration, once each, sorted.
    pub fn owners(&self) -> Vec<String> {
        let mut owners: Vec<String> = self
            .registrations(None)
            .into_iter()
            .map(|r| r.owner)
            .collect();
        owners.sort();
        owners.dedup();
        owners
    }

    fn chain(&self, context: &LifecycleContext, around: bool) -> Vec<Entry> {
        self.state.with(|state| {
            state
                .by_point
                .get(&context.point)
                .map(|live| {
                    live.iter()
                        .filter(|e| {
                            (e.registration.kind == RegistrationKind::Around) == around
                                && e.registration.scope.matches(context)
                        })
                        .cloned()
                        .collect()
                })
                .unwrap_or_default()
        })
    }

    async fn timed<F>(&self, entry: &Entry, fut: F) -> Result<HostValue, PortError>
    where
        F: Future<Output = Result<HostValue, PortError>>,
    {
        match entry.registration.timeout_s {
            Some(seconds) if !entry.host_timeout => match timeout_of(seconds) {
                Some(delay) => match timeout(&*self.timer, delay, fut).await {
                    Ok(out) => out,
                    Err(_) => Err(PortError::exception(TIMEOUT_ERROR.iter().copied(), "")),
                },
                None => fut.await,
            },
            _ => fut.await,
        }
    }

    async fn call(&self, entry: &Entry, context: LifecycleContext) -> Result<HostValue, PortError> {
        match &entry.registration.handler {
            Handler::Lifecycle(handler) => self.timed(entry, handler(context)).await,
            Handler::Around(_) => Err(PortError::exception(
                TYPE_ERROR.iter().copied(),
                "an around handler takes the context and next",
            )),
        }
    }

    async fn call_around(
        &self,
        entry: &Entry,
        context: LifecycleContext,
        next: AroundNext,
    ) -> Result<HostValue, PortError> {
        match &entry.registration.handler {
            Handler::Around(handler) => self.timed(entry, handler(context, next)).await,
            Handler::Lifecycle(_) => Err(PortError::exception(
                TYPE_ERROR.iter().copied(),
                "a lifecycle handler takes only the context",
            )),
        }
    }

    /// Run the chain at `context.point`: `observe`, then `decide`, then
    /// `transform`, then `notify`. `around` registrations need work to wrap,
    /// which only [`around`](Self::around) supplies.
    pub async fn dispatch(&self, context: LifecycleContext) -> Result<LifecycleOutcome, PortError> {
        let chain = self.chain(&context, false);
        if chain.is_empty() {
            return Ok(LifecycleOutcome {
                payload: point_payload_unchanged(&context),
                ..LifecycleOutcome::default()
            });
        }
        let mut failures: Vec<LifecycleFailure> = Vec::new();
        let mut current = context;
        for kind in [
            RegistrationKind::Observe,
            RegistrationKind::Decide,
            RegistrationKind::Transform,
            RegistrationKind::Notify,
        ] {
            for entry in chain.iter().filter(|e| e.registration.kind == kind) {
                let registration = &entry.registration;
                let raw = match self.call(entry, current.clone()).await {
                    Ok(raw) => raw,
                    Err(err @ PortError::Cancelled(_)) => return Err(err),
                    // A part of the wheel not built yet is not a handler
                    // that failed: no handler of the reference raises it.
                    Err(err) if err.is_unbuilt() => return Err(err),
                    Err(err) => {
                        let failure = failure(registration, &err);
                        failures.push(failure.clone());
                        if failure.isolated {
                            tracing::warn!(
                                target: LOGGER,
                                exc = %err,
                                "lifecycle {} handler failed at {} (owner={}); isolated",
                                registration.kind.as_str(),
                                registration.point.as_str(),
                                registration.owner
                            );
                            continue;
                        }
                        tracing::warn!(
                            target: LOGGER,
                            exc = %err,
                            "lifecycle {} handler failed at {} (owner={}); denying",
                            registration.kind.as_str(),
                            registration.point.as_str(),
                            registration.owner
                        );
                        return Ok(LifecycleOutcome {
                            verdict: LifecycleVerdict::Deny,
                            reason: failure.error,
                            approval_token: None,
                            payload: current.payload.clone(),
                            decided_by: registration.owner.clone(),
                            failures,
                        });
                    }
                };
                if matches!(kind, RegistrationKind::Observe | RegistrationKind::Notify) {
                    continue;
                }
                let raw = HandlerAnswer::of(&raw);
                let Some(decision) = read_decision(registration.kind, &raw) else {
                    let failure = unreadable(registration, &raw);
                    failures.push(failure.clone());
                    tracing::warn!(
                        target: LOGGER,
                        "lifecycle {} handler at {} (owner={}) returned '{}'; denying",
                        registration.kind.as_str(),
                        registration.point.as_str(),
                        registration.owner,
                        raw.type_name()
                    );
                    return Ok(LifecycleOutcome {
                        verdict: LifecycleVerdict::Deny,
                        reason: failure.error,
                        approval_token: None,
                        payload: current.payload.clone(),
                        decided_by: registration.owner.clone(),
                        failures,
                    });
                };
                if decision.verdict != LifecycleVerdict::Allow {
                    return Ok(LifecycleOutcome {
                        verdict: decision.verdict,
                        reason: decision.reason,
                        approval_token: decision.approval_token,
                        payload: decision
                            .replacement
                            .unwrap_or_else(|| current.payload.clone()),
                        decided_by: registration.owner.clone(),
                        failures,
                    });
                }
                if registration.kind == RegistrationKind::Transform
                    && let Some(replacement) = decision.replacement
                {
                    // What the transform returned is what everything
                    // downstream works with.
                    current = current.with_payload(replacement);
                }
            }
        }
        Ok(LifecycleOutcome {
            payload: current.payload.clone(),
            failures,
            ..LifecycleOutcome::default()
        })
    }

    /// Wrap `next` in the `around` chain registered at the coordinate.
    ///
    /// Handlers are entered in dispatch order, so the first-registered one is
    /// outermost. A handler that never awaits its `next` short-circuits: the
    /// work does not happen and its decision is the outcome. `next` may be
    /// awaited more than once; each call runs the rest of the chain again,
    /// and the last outcome it produced is the one the handler's answer is
    /// read against. An error of the work - a cancellation above all - is
    /// the error of the `next` the handler awaits.
    pub async fn around(
        &self,
        context: LifecycleContext,
        next: AroundNext,
    ) -> Result<LifecycleOutcome, PortError> {
        let chain = self.chain(&context, true);
        if chain.is_empty() {
            await_next(&next, context.clone()).await?;
            return Ok(LifecycleOutcome {
                payload: context.payload,
                ..LifecycleOutcome::default()
            });
        }
        let run = Arc::new(AroundRun {
            manager: self.clone(),
            chain,
            next,
            failures: LevelLock::new(Level::Cell, Vec::new()),
        });
        let outcome = run.clone().invoke(0, context).await?;
        let failures = run.failures.with(std::mem::take);
        let mut outcome = outcome;
        outcome.failures.extend(failures);
        Ok(outcome)
    }
}

/// One run of an `around` chain: what its levels share.
struct AroundRun {
    manager: HookManager,
    chain: Vec<Entry>,
    next: AroundNext,
    /// The failures of every level, in the order they happened.
    failures: LevelLock<Vec<LifecycleFailure>>,
}

/// A JSON value of an outcome, as the `next` of a handler returns it.
pub fn outcome_value(outcome: &LifecycleOutcome) -> Value {
    serde_json::to_value(outcome).unwrap_or(Value::Null)
}

impl AroundRun {
    fn invoke(
        self: Arc<Self>,
        index: usize,
        ctx: LifecycleContext,
    ) -> BoxFuture<'static, Result<LifecycleOutcome, PortError>> {
        Box::pin(async move {
            if index == self.chain.len() {
                await_next(&self.next, ctx.clone()).await?;
                return Ok(LifecycleOutcome {
                    payload: ctx.payload,
                    ..LifecycleOutcome::default()
                });
            }
            let entry = self.chain[index].clone();
            let registration = &entry.registration;
            // `inner_outcome["value"]`: the last outcome `next` produced.
            let produced: Arc<LevelLock<Option<LifecycleOutcome>>> =
                Arc::new(LevelLock::new(Level::Cell, None));
            let next: AroundNext = {
                let run = self.clone();
                let produced = produced.clone();
                Arc::new(move |passed: LifecycleContext| {
                    let run = run.clone();
                    let produced = produced.clone();
                    let point = passed.point;
                    Box::pin(async move {
                        match run.invoke(index + 1, passed).await {
                            Ok(outcome) => {
                                let value = outcome_value(&outcome);
                                produced.with(|p| *p = Some(outcome));
                                Ok(value)
                            }
                            Err(err) => Err(raise_through_next(point, err)),
                        }
                    })
                })
            };
            let raw = match self.manager.call_around(&entry, ctx.clone(), next).await {
                Ok(raw) => raw,
                Err(err @ PortError::Cancelled(_)) => return Err(err),
                // As in `dispatch`: an `UnbuiltError` is never a verdict.
                Err(err) if err.is_unbuilt() => return Err(err),
                Err(err) => {
                    let failure = failure(registration, &err);
                    self.failures.with(|f| f.push(failure.clone()));
                    tracing::warn!(
                        target: LOGGER,
                        exc = %err,
                        "lifecycle around handler failed at {} (owner={}); denying",
                        registration.point.as_str(),
                        registration.owner
                    );
                    return Ok(LifecycleOutcome {
                        verdict: LifecycleVerdict::Deny,
                        reason: failure.error,
                        payload: ctx.payload,
                        decided_by: registration.owner.clone(),
                        ..LifecycleOutcome::default()
                    });
                }
            };
            let produced = produced.with(Option::take);
            let raw = HandlerAnswer::of(&raw);
            if raw == HandlerAnswer::Nothing {
                return Ok(produced.unwrap_or_else(|| LifecycleOutcome {
                    verdict: LifecycleVerdict::Deny,
                    reason: format!(
                        "{}: around handler skipped next without deciding",
                        registration.owner
                    ),
                    payload: ctx.payload.clone(),
                    decided_by: registration.owner.clone(),
                    ..LifecycleOutcome::default()
                }));
            }
            let Some(decision) = read_decision(registration.kind, &raw) else {
                let failure = unreadable(registration, &raw);
                self.failures.with(|f| f.push(failure.clone()));
                return Ok(LifecycleOutcome {
                    verdict: LifecycleVerdict::Deny,
                    reason: failure.error,
                    payload: ctx.payload,
                    decided_by: registration.owner.clone(),
                    ..LifecycleOutcome::default()
                });
            };
            let payload = match (&decision.replacement, &produced) {
                (Some(replacement), _) => replacement.clone(),
                (None, Some(produced)) => produced.payload.clone(),
                (None, None) => ctx.payload.clone(),
            };
            if decision.verdict == LifecycleVerdict::Allow
                && let Some(mut produced) = produced
            {
                produced.payload = payload;
                return Ok(produced);
            }
            Ok(LifecycleOutcome {
                verdict: decision.verdict,
                reason: decision.reason,
                approval_token: decision.approval_token,
                payload,
                decided_by: if decision.verdict == LifecycleVerdict::Allow {
                    String::new()
                } else {
                    registration.owner.clone()
                },
                failures: Vec::new(),
            })
        })
    }
}

// --- the port ----------------------------------------------------------------

struct PortDisposer(LifecycleDisposer);

impl Disposer for PortDisposer {
    fn dispose(&self) -> bool {
        self.0.dispose()
    }

    fn disposed(&self) -> bool {
        self.0.disposed()
    }

    fn owner(&self) -> &str {
        &self.0.owner
    }

    fn point(&self) -> &HookEvent {
        &self.0.point
    }
}

/// The class chain of `ValueError`.
const VALUE_ERROR: &[&str] = &[
    "builtins.ValueError",
    "builtins.Exception",
    "builtins.BaseException",
];

/// The manager as the turn's lifecycle port. A host handler's calls consume
/// the drive's cancellation themselves (the binding's adapters await them
/// with `exec::cancel::cancellable_task`), so the turn awaits these futures
/// to their end rather than interrupting them.
impl LifecycleRegistry for HookManager {
    fn register(
        &self,
        _cx: &CallCx,
        point: HookEvent,
        kind: RegistrationKind,
        handler: Handler,
        args: RegisterArgs,
    ) -> Result<Arc<dyn Disposer>, PortError> {
        HookManager::register(self, point, kind, handler, args)
            .map(|d| Arc::new(PortDisposer(d)) as Arc<dyn Disposer>)
            .map_err(|message| PortError::exception(VALUE_ERROR.iter().copied(), message))
    }

    fn registrations(
        &self,
        _cx: &CallCx,
        point: Option<&HookEvent>,
    ) -> Result<Vec<LifecycleRegistration>, PortError> {
        Ok(HookManager::registrations(self, point))
    }

    fn dispatch<'a>(
        &'a self,
        _cx: &CallCx,
        context: LifecycleContext,
    ) -> PortFuture<'a, LifecycleOutcome> {
        crate::ports::native(HookManager::dispatch(self, context))
    }

    fn around<'a>(
        &'a self,
        _cx: &CallCx,
        context: LifecycleContext,
        next: AroundNext,
    ) -> PortFuture<'a, LifecycleOutcome> {
        crate::ports::native(HookManager::around(self, context, next))
    }
}
