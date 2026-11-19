// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The callables a host hands a turn policy of the reference, as the
//! primitives of the crate's policy.
//!
//! Each primitive is called the way the reference's policy calls it: the run
//! first (the object the policy was handed as `turn.engine`), then the
//! arguments in the reference's positions and keywords. What a callable
//! returns stays the host's object where the reference hands it on: an event
//! it made reaches the consumer as that very object, a wait its `park`
//! returned is the one `parked_event` is handed, an exception the turn
//! carries is the one passed back to the host.
//!
//! A primitive of the crate without an error channel (`backoff`,
//! `partial_content`) keeps what the host raised as pending; the next
//! primitive the policy calls, and the end of the application, raise it.

use std::collections::BTreeSet;
use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::interrupt::PendingInterrupt;
use protocore::contracts::types::ToolCall;
use protocore::exec::emitter::Closed;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::PortError;
use protocore::ports::contract::TurnEvent;
use protocore::ports::drive::{CallCx, PortStream};
use protocore::ports::policy::TurnState;
use protocore::runtime::turn_policies::{
    EventSink, EventSource, HistoryAppender, LlmTerminal, PolicyResult, PolicyStop, RunCounter,
    RunFn, StateChangeEmitter, await_port,
};
use pyo3::prelude::*;
use pyo3::types::PyList;

use crate::compat::convert::{Args, FromHost, ToHost, model_to_host};
use crate::compat::host::drive_of;
use crate::compat::stream::{HostStream, Item};
use crate::rt::callable::{Convert, HostEvent, HostFn, HostRun};
use crate::rt::host_error::{port_error_from_py, port_error_into_py};

const TOOL_CALL: &str = "protocore.contracts.types.ToolCall";

type Table = Arc<LevelLock<Vec<(String, Py<PyAny>)>>>;

/// One application of a policy built from the host's callables.
#[derive(Clone)]
pub(crate) struct HostCtx {
    pub(crate) run: HostRun,
    /// The host's objects of the events its callables made, by event id.
    origins: Table,
    /// The host's objects its `park` returned, by interrupt id.
    parked: Table,
    /// What a primitive without an error channel raised.
    pending: Arc<LevelLock<Option<PortError>>>,
}

fn table() -> Table {
    Arc::new(LevelLock::new(Level::Cell, Vec::new()))
}

impl HostCtx {
    pub(crate) fn new(run: Py<PyAny>) -> Self {
        Self {
            run: HostRun(Arc::new(run)),
            origins: table(),
            parked: table(),
            pending: Arc::new(LevelLock::new(Level::Cell, None)),
        }
    }

    /// `f(run, ...)`.
    pub(crate) fn args(&self) -> Args {
        Args::new().pos(self.run.clone())
    }

    /// What a primitive without an error channel raised, taken.
    pub(crate) fn take_pending(&self) -> Result<(), PortError> {
        match self.pending.with(Option::take) {
            Some(error) => Err(error),
            None => Ok(()),
        }
    }

    fn keep_pending(&self, error: PortError) {
        self.pending.with(|slot| {
            if slot.is_none() {
                *slot = Some(error);
            }
        });
    }

    fn remember(&self, event: &TurnEvent, object: Py<PyAny>) {
        self.origins
            .with(|all| all.push((event.id.clone(), object)));
    }

    /// The host's object of an event its callable made, removed.
    fn take_origin(&self, id: &str) -> Option<Py<PyAny>> {
        self.origins.with(|all| {
            all.iter()
                .position(|(known, _)| known == id)
                .map(|at| all.swap_remove(at).1)
        })
    }

    fn origin_ref(&self, py: Python<'_>, id: &str) -> Option<Py<PyAny>> {
        self.origins.with(|all| {
            all.iter()
                .find(|(known, _)| known == id)
                .map(|(_, obj)| obj.clone_ref(py))
        })
    }

    /// `value` (the facade's `TurnEvent`) as the crate's, its object kept.
    pub(crate) fn event_of(&self, value: &Bound<'_, PyAny>) -> PyResult<TurnEvent> {
        let made = HostEvent::from_host(value)?;
        self.remember(&made.event, made.object);
        Ok(made.event)
    }

    /// An event the host's callable made, already read as the crate's (on
    /// the loop's thread), its object kept: no Python is reached here.
    pub(crate) fn adopt(&self, made: HostEvent) -> TurnEvent {
        self.remember(&made.event, made.object);
        made.event
    }

    /// A call's value as an event, its object kept.
    pub(crate) fn event(&self) -> Convert<TurnEvent> {
        let me = self.clone();
        Box::new(move |py, value| {
            let made = HostEvent::from_host(&value).map_err(|err| port_error_from_py(py, err))?;
            me.remember(&made.event, made.object);
            Ok(made.event)
        })
    }

    /// A call's value as an event or `None`.
    pub(crate) fn maybe_event(&self) -> Convert<Option<TurnEvent>> {
        let me = self.clone();
        Box::new(move |py, value| {
            if value.is_none() {
                return Ok(None);
            }
            let made = HostEvent::from_host(&value).map_err(|err| port_error_from_py(py, err))?;
            me.remember(&made.event, made.object);
            Ok(Some(made.event))
        })
    }

    /// A call's value as a list of events.
    pub(crate) fn events(&self) -> Convert<Vec<TurnEvent>> {
        let me = self.clone();
        Box::new(move |py, value| {
            let mut out = Vec::new();
            let mut read = || -> PyResult<()> {
                for item in value.try_iter()? {
                    let made = HostEvent::from_host(&item?)?;
                    me.remember(&made.event, made.object);
                    out.push(made.event);
                }
                Ok(())
            };
            read().map_err(|err| port_error_from_py(py, err))?;
            Ok(out)
        })
    }

    /// The event as the host's object, when one of its callables made it.
    pub(crate) fn event_arg(&self, event: &TurnEvent) -> Lazy {
        let me = self.clone();
        let event = event.clone();
        Lazy::new(move |py| match me.origin_ref(py, &event.id) {
            Some(obj) => Ok(obj),
            None => event.to_host(py),
        })
    }

    /// The wait the host's `park` returned for `held`.
    pub(crate) fn parked_arg(&self, held: &PendingInterrupt) -> Lazy {
        let parked = self.parked.clone();
        let id = held.interrupt_id.clone();
        Lazy::new(move |py| {
            parked
                .with(|all| {
                    all.iter()
                        .find(|(known, _)| *known == id)
                        .map(|(_, obj)| obj.clone_ref(py))
                })
                .ok_or_else(|| {
                    pyo3::exceptions::PyRuntimeError::new_err(format!(
                        "no wait of the host's park answers to {id:?}"
                    ))
                })
        })
    }

    /// A call's value as a wait the run holds, the object kept.
    pub(crate) fn wait(&self) -> Convert<PendingInterrupt> {
        let parked = self.parked.clone();
        Box::new(move |py, value| {
            let read = || -> PyResult<PendingInterrupt> {
                let id: String = match value.getattr_opt("interrupt_id")? {
                    Some(id) => id.str()?.extract()?,
                    None => format!("host-wait-{}", value.as_ptr() as usize),
                };
                let text = |name: &str| -> PyResult<String> {
                    Ok(match value.getattr_opt(name)? {
                        Some(v) if !v.is_none() => v.str()?.extract()?,
                        _ => String::new(),
                    })
                };
                Ok(PendingInterrupt {
                    interrupt_id: id,
                    kind: protocore::contracts::interrupt::InterruptKind::Approval,
                    tool_call_id: text("tool_call_id")?,
                    tool_name: text("tool_name")?,
                    payload: serde_json::Map::new(),
                    created_at_ms: 0,
                    expires_at_ms: None,
                })
            };
            let made = read().map_err(|err| port_error_from_py(py, err))?;
            parked.with(|all| all.push((made.interrupt_id.clone(), value.unbind())));
            Ok(made)
        })
    }

    /// `async for event in f(run, ...): yield event`.
    pub(crate) async fn source(
        &self,
        cx: &CallCx,
        f: &HostFn,
        args: Args,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        self.take_pending()?;
        let stream = f.call(
            Some(cx),
            args,
            Box::new(|py, value| {
                HostStream::new(&value, read_host_event).map_err(|err| port_error_from_py(py, err))
            }),
        )?;
        self.pump(cx, stream, out).await
    }

    async fn pump(
        &self,
        cx: &CallCx,
        mut stream: HostStream<HostEvent>,
        out: &mut dyn EventSink,
    ) -> PolicyResult {
        loop {
            let Some(item) = await_port(cx, stream.next(cx)).await? else {
                return Ok(());
            };
            self.remember(&item.event, item.object);
            if out.emit(item.event).await.is_err() {
                await_port(cx, stream.aclose(cx)).await?;
                return Err(PolicyStop::Closed);
            }
        }
    }

    /// `f(run, ...)`, its value read by `convert`.
    pub(crate) fn call<T: Send + 'static>(
        &self,
        cx: &CallCx,
        f: &HostFn,
        args: Args,
        convert: Convert<T>,
    ) -> Result<T, PortError> {
        self.take_pending()?;
        f.call(Some(cx), args, convert)
    }

    /// `f(run, ...)`, its value read by its `FromHost`.
    pub(crate) fn value<T: FromHost>(
        &self,
        cx: &CallCx,
        f: &HostFn,
        args: Args,
    ) -> Result<T, PortError> {
        self.call(cx, f, args, crate::rt::callable::from_host::<T>())
    }

    /// `await f(run, ...)`.
    pub(crate) async fn awaited<T: Send + 'static>(
        &self,
        cx: &CallCx,
        f: &HostFn,
        args: Args,
        convert: Convert<T>,
    ) -> Result<T, PortError> {
        self.take_pending()?;
        f.call_async(Some(cx), args, convert).await
    }

    /// A sync call without a call context (a primitive of the crate that
    /// takes none); what the host raised is kept pending.
    pub(crate) fn detached<T: FromHost>(&self, f: &HostFn, args: Args, fallback: T) -> T {
        match f.call_value::<T>(None, args) {
            Ok(value) => value,
            Err(error) => {
                self.keep_pending(error);
                fallback
            }
        }
    }

    /// [`Self::detached`] with the value read by `convert`.
    pub(crate) fn detached_with<T: Send + 'static>(
        &self,
        f: &HostFn,
        args: Args,
        convert: Convert<T>,
        fallback: T,
    ) -> T {
        match f.call(None, args, convert) {
            Ok(value) => value,
            Err(error) => {
                self.keep_pending(error);
                fallback
            }
        }
    }

    /// The sink the crate's policy writes into: an event one of the host's
    /// callables made goes out as the host's object.
    pub(crate) fn sink<'a>(&self, cx: &'a CallCx, out: &'a mut dyn EventSink) -> OriginSink<'a> {
        OriginSink {
            cx,
            ctx: self.clone(),
            out,
        }
    }
}

fn read_host_event(value: &Bound<'_, PyAny>, _first: bool) -> PyResult<Item<HostEvent>> {
    HostEvent::from_host(value).map(Item::Value)
}

/// See [`HostCtx::sink`].
pub(crate) struct OriginSink<'a> {
    cx: &'a CallCx,
    ctx: HostCtx,
    out: &'a mut dyn EventSink,
}

impl EventSink for OriginSink<'_> {
    fn emit(&mut self, event: TurnEvent) -> BoxFuture<'_, Result<(), Closed>> {
        Box::pin(async move {
            let drive = drive_of(self.cx);
            let id = event.id.clone();
            if let (Some(drive), Some(obj)) = (drive, self.ctx.take_origin(&id)) {
                drive.remember_origin(&event, obj);
            }
            let emitted = self.out.emit(event).await;
            if let Some(drive) = drive {
                drive.forget_origin(&id);
            }
            emitted
        })
    }
}

/// What makes an argument on the loop's thread.
type MakeArg = Box<dyn FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send>;

/// An argument made on the loop's thread.
pub(crate) struct Lazy(MakeArg);

impl Lazy {
    pub(crate) fn new(f: impl FnOnce(Python<'_>) -> PyResult<Py<PyAny>> + Send + 'static) -> Self {
        Self(Box::new(f))
    }
}

impl ToHost for Lazy {
    fn to_host(self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        (self.0)(py)
    }
}

/// The exception `error` is, as the host's object.
pub(crate) fn exc(error: &PortError) -> Lazy {
    let error = error.clone();
    Lazy::new(move |py| Ok(port_error_into_py(py, &error).into_value(py).into_any()))
}

/// A tool call as the facade's `ToolCall`.
pub(crate) fn call_arg(call: &ToolCall) -> Lazy {
    let call = call.clone();
    Lazy::new(move |py| model_to_host(py, TOOL_CALL, &call))
}

/// Tool calls as a list of the facade's `ToolCall`.
pub(crate) fn calls_arg(calls: &[ToolCall]) -> Lazy {
    let calls = calls.to_vec();
    Lazy::new(move |py| {
        let list = PyList::empty(py);
        for call in &calls {
            list.append(model_to_host(py, TOOL_CALL, call)?)?;
        }
        Ok(list.into_any().unbind())
    })
}

/// A list of the facade's `ToolCall` as the crate's.
pub(crate) fn tool_calls_of(value: &Bound<'_, PyAny>) -> PyResult<Vec<ToolCall>> {
    value
        .try_iter()?
        .map(|c| crate::compat::convert::model_from_host::<ToolCall>(&c?, TOOL_CALL))
        .collect()
}

// ---- the primitives -----------------------------------------------------------

/// The callable `name` of a host object (a `RunCounter`, a
/// `TruncationSalvage`).
pub(crate) fn member(obj: &Bound<'_, PyAny>, name: &str) -> PyResult<HostFn> {
    Ok(HostFn::new(&obj.getattr(name)?))
}

/// `Callable[[Any], T]`: `f(run)`.
pub(crate) fn run_fn<T: FromHost>(ctx: &HostCtx, f: HostFn) -> RunFn<T> {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState| ctx.value::<T>(cx, &f, ctx.args()))
}

/// A `HistoryAppender` (`Callable[[Any], None]`): the value is not read.
pub(crate) fn appender(ctx: &HostCtx, f: HostFn) -> HistoryAppender {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState| {
        ctx.call(cx, &f, ctx.args(), Box::new(|_, _| Ok(())))
    })
}

/// A `RunCounter` of the host: `read`, `charge`, `reset`, each `f(run)`.
pub(crate) fn counter(ctx: &HostCtx, obj: &Bound<'_, PyAny>) -> PyResult<RunCounter> {
    Ok(RunCounter {
        read: run_fn(ctx, member(obj, "read")?),
        charge: run_fn(ctx, member(obj, "charge")?),
        reset: appender(ctx, member(obj, "reset")?),
    })
}

/// `StateChangeEmitter`: `f(run, reason)`, the event the host made.
pub(crate) fn state_change(ctx: &HostCtx, f: HostFn) -> StateChangeEmitter {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState, reason: &str| {
        ctx.call(cx, &f, ctx.args().pos(reason.to_owned()), ctx.event())
    })
}

/// `Callable[[Any], AsyncIterator[TurnEvent]]`: `f(run)`.
pub(crate) fn source(ctx: &HostCtx, f: HostFn) -> EventSource {
    let ctx = ctx.clone();
    protocore::runtime::turn_policies::event_source(
        move |cx: &CallCx, _: &dyn TurnState, out: &mut dyn EventSink| {
            let ctx = ctx.clone();
            let f = f.clone();
            Box::pin(async move { ctx.source(cx, &f, ctx.args(), out).await })
                as BoxFuture<'_, PolicyResult>
        },
    )
}

/// `TerminalEmitter`: `f(run, exc, kind=kind)`.
pub(crate) fn llm_terminal(ctx: &HostCtx, f: HostFn) -> LlmTerminal {
    let ctx = ctx.clone();
    protocore::runtime::turn_policies::llm_terminal(
        move |cx: &CallCx,
              _: &dyn TurnState,
              error: &PortError,
              kind: &str,
              out: &mut dyn EventSink| {
            let ctx = ctx.clone();
            let f = f.clone();
            let args = ctx.args().pos(exc(error)).kw("kind", kind.to_owned());
            Box::pin(async move { ctx.source(cx, &f, args, out).await })
                as BoxFuture<'_, PolicyResult>
        },
    )
}

/// `WindDownEntry`: `f(run, cause=cause, [detail=detail], [failure=...])`,
/// the keywords the reference's policy passes. `failure` is the facade's
/// `provider_failure_of(exc)` of the failure the turn carries.
pub(crate) fn wind_down(
    ctx: &HostCtx,
    f: HostFn,
    failure_of: Option<PortError>,
) -> protocore::runtime::turn_policies::run_ceilings::WindDownEntry {
    let ctx = ctx.clone();
    Arc::new(
        move |cx: &CallCx,
              _: &dyn TurnState,
              cause: &str,
              detail: Option<&str>,
              _failure: Option<&protocore::contracts::llm::ProviderFailure>| {
            let mut args = ctx.args().kw("cause", cause.to_owned());
            if let Some(detail) = detail {
                args = args.kw("detail", detail.to_owned());
            }
            if let Some(error) = &failure_of {
                let error = error.clone();
                args = args.kw(
                    "failure",
                    Lazy::new(move |py| {
                        let raised = port_error_into_py(py, &error).into_value(py);
                        Ok(crate::bind::leaves::facade_attr(
                            py,
                            "protocore.contracts.llm",
                            "provider_failure_of",
                        )?
                        .call1((raised,))?
                        .unbind())
                    }),
                );
            }
            ctx.call(cx, &f, args, ctx.events())
        },
    )
}

/// `WindDownBudget`: `f(run, assistant_message_idx)`.
pub(crate) fn wind_down_budget(
    ctx: &HostCtx,
    f: HostFn,
) -> protocore::runtime::turn_policies::run_ceilings::WindDownBudget {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState, index: i64| {
        ctx.value::<i64>(cx, &f, ctx.args().pos(index))
    })
}

/// `ToolDispatcher`: `f(run, call)`.
pub(crate) fn dispatcher(
    ctx: &HostCtx,
    f: HostFn,
) -> protocore::runtime::turn_policies::sibling_walk::ToolDispatcher {
    let ctx = ctx.clone();
    protocore::runtime::turn_policies::sibling_walk::tool_dispatcher(
        move |cx: &CallCx, _: &dyn TurnState, call: &ToolCall, out: &mut dyn EventSink| {
            let ctx = ctx.clone();
            let f = f.clone();
            let args = ctx.args().pos(call_arg(call));
            Box::pin(async move { ctx.source(cx, &f, args, out).await })
                as BoxFuture<'_, PolicyResult>
        },
    )
}

/// `CallParker`: `f(run, call_id, event=event)` or `f(run, call_id)`.
pub(crate) fn parker(
    ctx: &HostCtx,
    f: HostFn,
) -> protocore::runtime::turn_policies::sibling_walk::CallParker {
    let ctx = ctx.clone();
    Arc::new(
        move |cx: &CallCx, _: &dyn TurnState, call_id: &str, event: Option<&TurnEvent>| {
            let mut args = ctx.args().pos(call_id.to_owned());
            if let Some(event) = event {
                args = args.kw("event", ctx.event_arg(event));
            }
            ctx.call(cx, &f, args, ctx.wait())
        },
    )
}

/// `ParkedAnnouncer`: `f(run, held)`, the wait the host's `park` returned.
pub(crate) fn parked_event(
    ctx: &HostCtx,
    f: HostFn,
) -> protocore::runtime::turn_policies::truncated_tool_call::ParkedAnnouncer {
    let ctx = ctx.clone();
    Arc::new(
        move |cx: &CallCx, _: &dyn TurnState, held: &PendingInterrupt| {
            ctx.call(cx, &f, ctx.args().pos(ctx.parked_arg(held)), ctx.event())
        },
    )
}

/// `ResultIsTerminal`: `f(run, call_id)`.
pub(crate) fn result_is_terminal(
    ctx: &HostCtx,
    f: HostFn,
) -> protocore::runtime::turn_policies::truncated_tool_call::ResultIsTerminal {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState, call_id: &str| {
        ctx.value::<bool>(cx, &f, ctx.args().pos(call_id.to_owned()))
    })
}

/// `Callable[[Any, ToolCall], T]`.
pub(crate) fn call_fn<T: FromHost>(
    ctx: &HostCtx,
    f: HostFn,
) -> protocore::runtime::turn_policies::CallFn<T> {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState, call: &ToolCall| {
        ctx.value::<T>(cx, &f, ctx.args().pos(call_arg(call)))
    })
}

/// `Callable[[Any, Sequence[ToolCall]], T]`.
pub(crate) fn calls_fn<T: FromHost>(
    ctx: &HostCtx,
    f: HostFn,
) -> protocore::runtime::turn_policies::CallsFn<T> {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState, calls: &[ToolCall]| {
        ctx.value::<T>(cx, &f, ctx.args().pos(calls_arg(calls)))
    })
}

/// `Callable[[Any, str | None], None]`.
pub(crate) fn maybe_str_appender(
    ctx: &HostCtx,
    f: HostFn,
) -> protocore::runtime::turn_policies::MaybeStrFn<()> {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState, value: Option<&str>| {
        ctx.call(
            cx,
            &f,
            ctx.args().pos(value.map(str::to_owned)),
            Box::new(|_, _| Ok(())),
        )
    })
}

/// `Callable[[Any], frozenset[str]]`.
pub(crate) fn names_fn(ctx: &HostCtx, f: HostFn) -> RunFn<BTreeSet<String>> {
    let ctx = ctx.clone();
    Arc::new(move |cx: &CallCx, _: &dyn TurnState| {
        ctx.call(
            cx,
            &f,
            ctx.args(),
            Box::new(|py, value| {
                let read = || -> PyResult<BTreeSet<String>> {
                    value.try_iter()?.map(|n| n?.extract::<String>()).collect()
                };
                read().map_err(|err| port_error_from_py(py, err))
            }),
        )
    })
}

/// `Callable[[ToolCall], str]` of a primitive without a call context.
pub(crate) fn partial_content(
    ctx: &HostCtx,
    f: HostFn,
) -> Arc<dyn Fn(&ToolCall) -> String + Send + Sync> {
    let ctx = ctx.clone();
    Arc::new(move |call: &ToolCall| {
        ctx.detached::<String>(&f, Args::new().pos(call_arg(call)), String::new())
    })
}

/// `Callable[[Any, X], TurnEvent]` with the extra arguments `args`.
pub(crate) fn event_with(
    ctx: &HostCtx,
    f: &HostFn,
    cx: &CallCx,
    args: Args,
) -> Result<TurnEvent, PortError> {
    ctx.call(cx, f, args, ctx.event())
}
