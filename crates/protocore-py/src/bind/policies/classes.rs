// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The policy classes of `protocore.runtime.turn_policies.*` a host builds
//! from its own callables: `AnswerFloorPolicy`, `CancellationPolicy`,
//! `EmptyCompletionGuardPolicy`, `EmptyModelTurnPolicy`,
//! `LongFileConvergencePolicy`, `OutputCapRecoveryPolicy`,
//! `ProviderFailurePolicy`, `StreamLoopGuardPolicy`, `RunCeilingsPolicy`,
//! `TerminalToolFinishPolicy`, `TruncatedToolCallRecoveryPolicy`.
//!
//! Each is the reference's class: built with its keywords (the callables
//! kept as its `_<name>` attributes), `name` and `coordinates` on the class,
//! open to subclassing. Its decision is the crate's policy of the same name
//! (`protocore::runtime::turn_policies`), built per application from the
//! callables the instance reads as `self._<name>` at that moment
//! ([`super::host_fns`]). `apply(turn)` is an async generator over the turn
//! the host hands it ([`super::host_turn`]); in a turn of the native engine a
//! policy whose `apply` is the class's runs as the crate's policy directly
//! ([`native_policy`]).
//!
//! The reference's policy reaches its private steps (`_recover`,
//! `_wind_down`, ...) through `self`; the crate's runs its own. A subclass
//! that replaces one is refused loudly when the policy is applied, rather
//! than having its step skipped without a word.

use std::sync::Arc;

use futures::future::BoxFuture;
use protocore::contracts::turn_policy::TurnContext;
use protocore::contracts::types::ToolCall;
use protocore::ports::PortError;
use protocore::ports::contract::TurnEvent;
use protocore::ports::drive::CallCx;
use protocore::ports::policy::TurnState;
use protocore::runtime::loop_state::LoopState;
use protocore::runtime::turn_policies as tp;
use protocore::runtime::turn_policies::{EventSink, NativeTurnPolicy, PolicyResult, PolicyStop};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple, PyType};

use super::host_fns::{self as hf, HostCtx, Lazy, exc};
use super::host_turn::{self, Stored};
use crate::compat::convert::{Args, ToHost};
use crate::compat::stream::{HostStream, Item};
use crate::rt::callable::HostFn;
use crate::rt::host_error::port_error_from_py;
use crate::surface::namespace;

/// `self._<name>` of the policy object, as a callable.
fn get(policy: &Bound<'_, PyAny>, name: &str) -> PyResult<HostFn> {
    Ok(HostFn::new(&policy.getattr(name)?))
}

/// `self._<name>`, an object whose members are callables.
fn obj<'py>(policy: &Bound<'py, PyAny>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    policy.getattr(name)
}

/// Refuse a subclass (or an instance) that replaces one of the reference's
/// private steps the crate's policy runs itself.
fn refuse_steps(
    policy: &Bound<'_, PyAny>,
    native: &Bound<'_, PyType>,
    class: &str,
    steps: &[&str],
) -> PyResult<()> {
    if steps.is_empty() {
        return Ok(());
    }
    let kind = policy.get_type();
    let mut owners: Vec<(Bound<'_, PyAny>, String)> = Vec::new();
    if let Some(own) = policy.getattr_opt("__dict__")? {
        owners.push((own, "the instance".to_owned()));
    }
    if !kind.is(native) {
        for base in kind.mro().iter() {
            if base.is(native) {
                break;
            }
            let name = base.getattr("__qualname__")?.extract::<String>()?;
            owners.push((base.getattr("__dict__")?, name));
        }
    }
    for (namespace, owner) in owners {
        for &step in steps {
            if namespace.contains(step)? {
                crate::surface::unbuilt::note_unbuilt_hit();
                return Err(crate::surface::unbuilt::UnbuiltError::new_err(format!(
                    "{class}.apply with {step} replaced (on {owner}) is not built yet: the \
                     native policy runs its own {step} and would never call the replacement"
                )));
            }
        }
    }
    Ok(())
}

/// What builds the crate's policy from the host's object for one
/// application.
type Builder =
    fn(&Bound<'_, PyAny>, &HostCtx, &TurnContext, &Stored) -> PyResult<Arc<dyn NativeTurnPolicy>>;

/// A policy class of the reference, natively.
macro_rules! policy_class {
    (
        $rust:ident = $py:literal in $module:literal;
        name: $name:expr;
        coordinates: $coords:expr;
        steps: [$($step:literal),* $(,)?];
        signature: $sig:literal;
        fields: [$($field:ident => $attr:literal / $kw:literal),* $(,)?];
        build: $build:expr;
    ) => {
        #[pyclass(name = $py, module = $module, subclass)]
        pub(crate) struct $rust {
            $(
                #[pyo3(get, set, name = $attr)]
                $field: Option<Py<PyAny>>,
            )*
        }

        crate::gc::gc_class!($rust {
            traverse: [$($field),*],
            clear: [$($field),*]
        });

        impl $rust {
            const STEPS: &'static [&'static str] = &[$($step),*];
            const BUILD: Builder = $build;
        }

        #[pymethods]
        impl $rust {
            #[new]
            #[pyo3(signature = (*_args, **_kwargs))]
            fn __new__(_args: &Bound<'_, PyTuple>, _kwargs: Option<&Bound<'_, PyDict>>) -> Self {
                Self { $($field: None),* }
            }

            /// The reference's keyword-only constructor; each callable is
            /// kept as `self._<name>`.
            #[pyo3(signature = (*args, **kwargs))]
            fn __init__(
                &mut self,
                args: &Bound<'_, PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<()> {
                let py = args.py();
                crate::types::interpreter::check_method_call(
                    py,
                    concat!($py, ".__init__"),
                    $sig,
                    args,
                    kwargs,
                )?;
                $(
                    self.$field = Some(match kwargs.map(|k| k.get_item($kw)).transpose()?.flatten() {
                        Some(value) => value.unbind(),
                        None => py.None(),
                    });
                )*
                Ok(())
            }

            /// An attribute of the object is written: what the object is
            /// built from is the host's to change (`monkeypatch.setattr`), and
            /// a turn that asks the core's set runs the changed object.
            fn __setattr__(
                slf: &Bound<'_, Self>,
                name: &Bound<'_, pyo3::types::PyString>,
                value: &Bound<'_, PyAny>,
            ) -> PyResult<()> {
                let py = slf.py();
                py.import("builtins")?
                    .getattr("object")?
                    .call_method1("__setattr__", (slf, name, value))?;
                crate::bind::query_a::core_policies::note_changed(py)
            }

            /// `del policy.<name>`: as [`Self::__setattr__`].
            fn __delattr__(
                slf: &Bound<'_, Self>,
                name: &Bound<'_, pyo3::types::PyString>,
            ) -> PyResult<()> {
                let py = slf.py();
                py.import("builtins")?
                    .getattr("object")?
                    .call_method1("__delattr__", (slf, name))?;
                crate::bind::query_a::core_policies::note_changed(py)
            }

            /// Interned, as the pin's class constant is.
            #[classattr]
            fn name(py: Python<'_>) -> Py<pyo3::types::PyString> {
                pyo3::types::PyString::intern(py, $name).unbind()
            }

            /// `async for event in policy.apply(turn)`.
            fn apply(slf: &Bound<'_, Self>, turn: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
                let py = slf.py();
                if let Some(made) =
                    crate::bind::query_a::core_policies::apply_if_core(slf.as_any(), turn)?
                {
                    return Ok(made);
                }
                refuse_steps(slf.as_any(), &py.get_type::<Self>(), $py, Self::STEPS)?;
                let stored = host_turn::stored_slot();
                let kept = stored.clone();
                host_turn::apply(
                    slf.as_any(),
                    turn,
                    Box::new(move |policy, ctx, native| (Self::BUILD)(policy, ctx, native, &kept)),
                    stored,
                )
            }
        }

        impl NativeClass for $rust {
            fn coordinates() -> &'static [protocore::contracts::turn_policy::TurnCoordinate] {
                $coords
            }
            const FACADE_MODULE: &'static str = $module;
        }
    };
}

/// What the registration reads of a class.
pub(crate) trait NativeClass: pyo3::PyTypeInfo {
    fn coordinates() -> &'static [protocore::contracts::turn_policy::TurnCoordinate];
    const FACADE_MODULE: &'static str;
}

// ---- the primitives of several policies ------------------------------------------

/// `Callable[[Any, A...], TurnEvent]` with the arguments `extra`.
fn event_call(
    ctx: &HostCtx,
    cx: &CallCx,
    f: &HostFn,
    extra: impl FnOnce(Args) -> Args,
) -> Result<TurnEvent, PortError> {
    hf::event_with(ctx, f, cx, extra(ctx.args()))
}

// ---- CancellationPolicy -----------------------------------------------------------

policy_class! {
    PyCancellationPolicy = "CancellationPolicy" in "protocore.runtime.turn_policies.cancellation";
    name: tp::cancellation::CancellationPolicy::NAME;
    coordinates: &tp::cancellation::CancellationPolicy::COORDINATES;
    steps: [];
    signature: "self, *, teardown";
    fields: [teardown => "_teardown" / "teardown"];
    build: |p, ctx, _turn, _stored| {
        Ok(Arc::new(tp::cancellation::CancellationPolicy::new(hf::source(ctx, get(p, "_teardown")?))))
    };
}

// ---- TerminalToolFinishPolicy ------------------------------------------------------

policy_class! {
    PyTerminalToolFinishPolicy = "TerminalToolFinishPolicy" in "protocore.runtime.turn_policies.terminal_tool_finish";
    name: tp::terminal_tool_finish::TerminalToolFinishPolicy::NAME;
    coordinates: &tp::terminal_tool_finish::TerminalToolFinishPolicy::COORDINATES;
    steps: [];
    signature: "self, *, pair_orphans";
    fields: [pair_orphans => "_pair_orphans" / "pair_orphans"];
    build: |p, ctx, _turn, _stored| {
        Ok(Arc::new(tp::terminal_tool_finish::TerminalToolFinishPolicy::new(
            hf::appender(ctx, get(p, "_pair_orphans")?),
        )))
    };
}

// ---- LongFileConvergencePolicy -----------------------------------------------------

/// An item of the long-file driver: an event, or whether a tool was forced.
enum DriveItem {
    Event(crate::rt::callable::HostEvent),
    Forced(bool),
}

/// An item as the driver yielded it, read on the loop's thread where the
/// call into the host is finished: the event is the crate's by the time the
/// turn sees it, so nothing of the turn's own work reaches into Python.
fn read_drive_item(value: &Bound<'_, PyAny>, _first: bool) -> PyResult<Item<DriveItem>> {
    use crate::compat::convert::FromHost;

    if value.is_instance_of::<pyo3::types::PyBool>() {
        return Ok(Item::Value(DriveItem::Forced(value.is_truthy()?)));
    }
    Ok(Item::Value(DriveItem::Event(
        crate::rt::callable::HostEvent::from_host(value)?,
    )))
}

/// `LongFileDrive`: `async for produced in f(run)`, an event or a `bool`.
fn long_file_drive(ctx: &HostCtx, f: HostFn) -> tp::longfile::LongFileDrive {
    let ctx = ctx.clone();
    tp::longfile::long_file_drive(
        move |cx: &CallCx, _: &dyn TurnState, out: &mut dyn EventSink| {
            let ctx = ctx.clone();
            let f = f.clone();
            Box::pin(async move {
                ctx.take_pending()?;
                let mut stream = f.call(
                    Some(cx),
                    ctx.args(),
                    Box::new(|py, value| {
                        HostStream::new(&value, read_drive_item)
                            .map_err(|err| port_error_from_py(py, err))
                    }),
                )?;
                let mut forced = false;
                loop {
                    let Some(item) = tp::await_port(
                        cx,
                        protocore::ports::drive::PortStream::next(&mut stream, cx),
                    )
                    .await?
                    else {
                        return Ok(forced);
                    };
                    match item {
                        DriveItem::Forced(flag) => forced = flag,
                        DriveItem::Event(made) => {
                            let event = ctx.adopt(made);
                            if out.emit(event).await.is_err() {
                                tp::await_port(
                                    cx,
                                    protocore::ports::drive::PortStream::aclose(&mut stream, cx),
                                )
                                .await?;
                                return Err(PolicyStop::Closed);
                            }
                        }
                    }
                }
            }) as BoxFuture<'_, Result<bool, PolicyStop>>
        },
    )
}

policy_class! {
    PyLongFileConvergencePolicy = "LongFileConvergencePolicy" in "protocore.runtime.turn_policies.longfile";
    name: tp::longfile::LongFileConvergencePolicy::NAME;
    coordinates: &tp::longfile::LongFileConvergencePolicy::COORDINATES;
    steps: ["_converge"];
    signature: "self, *, seal, drive";
    fields: [seal => "_seal" / "seal", drive => "_drive" / "drive"];
    build: |p, ctx, _turn, _stored| {
        Ok(Arc::new(tp::longfile::LongFileConvergencePolicy::new(
            hf::source(ctx, get(p, "_seal")?),
            long_file_drive(ctx, get(p, "_drive")?),
        )))
    };
}

// ---- StreamLoopGuardPolicy ----------------------------------------------------------

policy_class! {
    PyStreamLoopGuardPolicy = "StreamLoopGuardPolicy" in "protocore.runtime.turn_policies.repeat_guard";
    name: tp::repeat_guard::StreamLoopGuardPolicy::NAME;
    coordinates: &tp::repeat_guard::StreamLoopGuardPolicy::COORDINATES;
    steps: [];
    signature: "self, *, nudges, block_identical, guard_event";
    fields: [
        nudges => "_nudges" / "nudges",
        block_identical => "_block_identical" / "block_identical",
        guard_event => "_guard_event" / "guard_event",
    ];
    build: |p, ctx, _turn, _stored| {
        let nudges = hf::counter(ctx, &obj(p, "_nudges")?)?;
        let block = get(p, "_block_identical")?;
        let c1 = ctx.clone();
        let block_identical: tp::repeat_guard::IdenticalCallFilter = Arc::new(
            move |cx: &CallCx, _: &dyn TurnState, calls: &[ToolCall], n: i64| {
                let me = c1.clone();
                c1.call(
                    cx,
                    &block,
                    c1.args().pos(hf::calls_arg(calls)).pos(n),
                    Box::new(move |py, value| {
                        let read = || -> PyResult<(Vec<ToolCall>, Vec<TurnEvent>)> {
                            let (calls, events): (Bound<'_, PyAny>, Bound<'_, PyAny>) = value.extract()?;
                            let mut out = Vec::new();
                            for event in events.try_iter()? {
                                out.push(me.event_of(&event?)?);
                            }
                            Ok((hf::tool_calls_of(&calls)?, out))
                        };
                        read().map_err(|err| port_error_from_py(py, err))
                    }),
                )
            },
        );
        let guard = get(p, "_guard_event")?;
        let c2 = ctx.clone();
        let guard_event: tp::repeat_guard::GuardEvent = Arc::new(
            move |cx: &CallCx, _: &dyn TurnState, kind: &str, n: i64, stripped: i64| {
                event_call(&c2, cx, &guard, |a| a.pos(kind.to_owned()).pos(n).pos(stripped))
            },
        );
        Ok(Arc::new(tp::repeat_guard::StreamLoopGuardPolicy::new(nudges, block_identical, guard_event)))
    };
}

// ---- AnswerFloorPolicy --------------------------------------------------------------

fn pointer_tuple(evidence: Option<&tp::answer_floor::PointerEvidence>) -> Lazy {
    let evidence = evidence.cloned();
    Lazy::new(move |py| match evidence {
        Some((path, answer, written)) => Ok(PyTuple::new(
            py,
            [
                path.into_pyobject(py)?.into_any().unbind(),
                answer.into_pyobject(py)?.into_any().unbind(),
                written.into_pyobject(py)?.into_any().unbind(),
            ],
        )?
        .into_any()
        .unbind()),
        None => Ok(py.None()),
    })
}

policy_class! {
    PyAnswerFloorPolicy = "AnswerFloorPolicy" in "protocore.runtime.turn_policies.answer_floor";
    name: tp::answer_floor::AnswerFloorPolicy::NAME;
    coordinates: &tp::answer_floor::AnswerFloorPolicy::COORDINATES;
    steps: [];
    signature: "self, *, applies, pointer, charge_pointer, release_pointer, spend_short_answer_repair, append_repair, log, state_change";
    fields: [
        applies => "_applies" / "applies",
        pointer => "_pointer" / "pointer",
        charge_pointer => "_charge_pointer" / "charge_pointer",
        release_pointer => "_release_pointer" / "release_pointer",
        spend_short_answer_repair => "_spend_short_answer_repair" / "spend_short_answer_repair",
        append_repair => "_append_repair" / "append_repair",
        log => "_log" / "log",
        state_change => "_state_change" / "state_change",
    ];
    build: |p, ctx, _turn, _stored| {
        let pointer = get(p, "_pointer")?;
        let c1 = ctx.clone();
        let log = get(p, "_log")?;
        let c2 = ctx.clone();
        Ok(Arc::new(tp::answer_floor::AnswerFloorPolicy::new(tp::answer_floor::AnswerFloorArgs {
            applies: hf::run_fn(ctx, get(p, "_applies")?),
            pointer: Arc::new(move |cx: &CallCx, _: &dyn TurnState| {
                c1.call(cx, &pointer, c1.args(), Box::new(|py, value| {
                    if value.is_none() {
                        return Ok(None);
                    }
                    value.extract::<(String, i64, i64)>().map(Some).map_err(|err| port_error_from_py(py, err))
                }))
            }),
            charge_pointer: hf::run_fn(ctx, get(p, "_charge_pointer")?),
            release_pointer: hf::appender(ctx, get(p, "_release_pointer")?),
            spend_short_answer_repair: hf::appender(ctx, get(p, "_spend_short_answer_repair")?),
            append_repair: hf::appender(ctx, get(p, "_append_repair")?),
            log: Arc::new(move |cx: &CallCx, _: &dyn TurnState, evidence, attempt: i64| {
                c2.call(
                    cx,
                    &log,
                    c2.args().pos(pointer_tuple(evidence)).pos(attempt),
                    Box::new(|_, _| Ok(())),
                )
            }),
            state_change: hf::state_change(ctx, get(p, "_state_change")?),
        })))
    };
}

// ---- EmptyCompletionGuardPolicy ------------------------------------------------------

policy_class! {
    PyEmptyCompletionGuardPolicy = "EmptyCompletionGuardPolicy" in "protocore.runtime.turn_policies.empty_completion";
    name: tp::empty_completion::EmptyCompletionGuardPolicy::NAME;
    coordinates: &tp::empty_completion::EmptyCompletionGuardPolicy::COORDINATES;
    steps: ["_empty"];
    signature: "self, *, has_terminal_tool_result, has_final_answer, redrives_spent, charge_redrive, append_redrive_nudge, empty_terminal, voluntary_completion, state_change";
    fields: [
        has_terminal_tool_result => "_has_terminal_tool_result" / "has_terminal_tool_result",
        has_final_answer => "_has_final_answer" / "has_final_answer",
        redrives_spent => "_redrives_spent" / "redrives_spent",
        charge_redrive => "_charge_redrive" / "charge_redrive",
        append_redrive_nudge => "_append_redrive_nudge" / "append_redrive_nudge",
        empty_terminal => "_empty_terminal" / "empty_terminal",
        voluntary_completion => "_voluntary_completion" / "voluntary_completion",
        state_change => "_state_change" / "state_change",
    ];
    build: |p, ctx, _turn, _stored| {
        Ok(Arc::new(tp::empty_completion::EmptyCompletionGuardPolicy::new(
            tp::empty_completion::EmptyCompletionGuardArgs {
                has_terminal_tool_result: hf::run_fn(ctx, get(p, "_has_terminal_tool_result")?),
                has_final_answer: hf::run_fn(ctx, get(p, "_has_final_answer")?),
                redrives_spent: hf::run_fn(ctx, get(p, "_redrives_spent")?),
                charge_redrive: hf::appender(ctx, get(p, "_charge_redrive")?),
                append_redrive_nudge: hf::appender(ctx, get(p, "_append_redrive_nudge")?),
                empty_terminal: hf::source(ctx, get(p, "_empty_terminal")?),
                voluntary_completion: hf::source(ctx, get(p, "_voluntary_completion")?),
                state_change: hf::state_change(ctx, get(p, "_state_change")?),
            },
        )))
    };
}

// ---- EmptyModelTurnPolicy -------------------------------------------------------------

policy_class! {
    PyEmptyModelTurnPolicy = "EmptyModelTurnPolicy" in "protocore.runtime.turn_policies.empty_model_turn";
    name: tp::empty_model_turn::EmptyModelTurnPolicy::NAME;
    coordinates: &tp::empty_model_turn::EmptyModelTurnPolicy::COORDINATES;
    steps: ["_thinking_trap", "_length_cut", "_nothing_consumable"];
    signature: "self, *, empty_rounds, reasoning_cut_rounds, post_tool_nudges, append_continue_prompt, append_post_tool_nudge, continue_prompt_event, reasoning_cut_step, reasoning_cut_restore, append_reasoning_cut_nudge, reasoning_cut_event, enter_wind_down, wind_down_budget, llm_terminal, state_change, forcing_terminal_call";
    fields: [
        empty_rounds => "_empty_rounds" / "empty_rounds",
        reasoning_cut_rounds => "_reasoning_cut_rounds" / "reasoning_cut_rounds",
        post_tool_nudges => "_post_tool_nudges" / "post_tool_nudges",
        append_continue_prompt => "_append_continue_prompt" / "append_continue_prompt",
        append_post_tool_nudge => "_append_post_tool_nudge" / "append_post_tool_nudge",
        continue_prompt_event => "_continue_prompt_event" / "continue_prompt_event",
        reasoning_cut_step => "_reasoning_cut_step" / "reasoning_cut_step",
        reasoning_cut_restore => "_reasoning_cut_restore" / "reasoning_cut_restore",
        append_reasoning_cut_nudge => "_append_reasoning_cut_nudge" / "append_reasoning_cut_nudge",
        reasoning_cut_event => "_reasoning_cut_event" / "reasoning_cut_event",
        enter_wind_down => "_enter_wind_down" / "enter_wind_down",
        wind_down_budget => "_wind_down_budget" / "wind_down_budget",
        llm_terminal => "_llm_terminal" / "llm_terminal",
        state_change => "_state_change" / "state_change",
        forcing_terminal_call => "_forcing_terminal_call" / "forcing_terminal_call",
    ];
    build: |p, ctx, _turn, _stored| {
        let prompt = get(p, "_continue_prompt_event")?;
        let c1 = ctx.clone();
        let step = get(p, "_reasoning_cut_step")?;
        let c2 = ctx.clone();
        let cut = get(p, "_reasoning_cut_event")?;
        let c3 = ctx.clone();
        Ok(Arc::new(tp::empty_model_turn::EmptyModelTurnPolicy::new(
            tp::empty_model_turn::EmptyModelTurnArgs {
                empty_rounds: hf::counter(ctx, &obj(p, "_empty_rounds")?)?,
                reasoning_cut_rounds: hf::counter(ctx, &obj(p, "_reasoning_cut_rounds")?)?,
                post_tool_nudges: hf::counter(ctx, &obj(p, "_post_tool_nudges")?)?,
                append_continue_prompt: hf::appender(ctx, get(p, "_append_continue_prompt")?),
                append_post_tool_nudge: hf::appender(ctx, get(p, "_append_post_tool_nudge")?),
                continue_prompt_event: Arc::new(move |cx: &CallCx, _: &dyn TurnState, round: i64, chars: i64| {
                    event_call(&c1, cx, &prompt, |a| a.pos(round).pos(chars))
                }),
                reasoning_cut_step: Arc::new(move |cx: &CallCx, _: &dyn TurnState, round: i64| {
                    c2.value::<Option<String>>(cx, &step, c2.args().pos(round))
                }),
                reasoning_cut_restore: hf::appender(ctx, get(p, "_reasoning_cut_restore")?),
                append_reasoning_cut_nudge: hf::appender(ctx, get(p, "_append_reasoning_cut_nudge")?),
                reasoning_cut_event: Arc::new(
                    move |cx: &CallCx,
                          _: &dyn TurnState,
                          round: i64,
                          change: &str,
                          chars: i64,
                          reason: Option<&str>| {
                        event_call(&c3, cx, &cut, |a| {
                            a.pos(round)
                                .pos(change.to_owned())
                                .pos(chars)
                                .pos(reason.map(str::to_owned))
                        })
                    },
                ),
                enter_wind_down: hf::wind_down(ctx, get(p, "_enter_wind_down")?, None),
                wind_down_budget: hf::wind_down_budget(ctx, get(p, "_wind_down_budget")?),
                llm_terminal: hf::llm_terminal(ctx, get(p, "_llm_terminal")?),
                state_change: hf::state_change(ctx, get(p, "_state_change")?),
                forcing_terminal_call: hf::run_fn(ctx, get(p, "_forcing_terminal_call")?),
            },
        )))
    };
}

// ---- RunCeilingsPolicy -------------------------------------------------------------

policy_class! {
    PyRunCeilingsPolicy = "RunCeilingsPolicy" in "protocore.runtime.turn_policies.run_ceilings";
    name: tp::run_ceilings::RunCeilingsPolicy::NAME;
    coordinates: &tp::run_ceilings::RunCeilingsPolicy::COORDINATES;
    steps: ["_before_the_message", "_at_the_turn_cap", "_spent_turn_budget", "_wind_down"];
    signature: "self, *, tool_call_budget_reached, deadline_reached, has_terminal_tool_result, has_final_answer, enter_wind_down, wind_down_budget, llm_terminal, precondition_exhausted, precondition_terminal, wind_down_armed, wind_down_finalize, pair_orphans, transition_event, message_stop, log_output_budget_exhausted";
    fields: [
        tool_call_budget_reached => "_tool_call_budget_reached" / "tool_call_budget_reached",
        deadline_reached => "_deadline_reached" / "deadline_reached",
        has_terminal_tool_result => "_has_terminal_tool_result" / "has_terminal_tool_result",
        has_final_answer => "_has_final_answer" / "has_final_answer",
        enter_wind_down => "_enter_wind_down" / "enter_wind_down",
        wind_down_budget => "_wind_down_budget" / "wind_down_budget",
        llm_terminal => "_llm_terminal" / "llm_terminal",
        precondition_exhausted => "_precondition_exhausted" / "precondition_exhausted",
        precondition_terminal => "_precondition_terminal" / "precondition_terminal",
        wind_down_armed => "_wind_down_armed" / "wind_down_armed",
        wind_down_finalize => "_wind_down_finalize" / "wind_down_finalize",
        pair_orphans => "_pair_orphans" / "pair_orphans",
        transition_event => "_transition_event" / "transition_event",
        message_stop => "_message_stop" / "message_stop",
        log_output_budget_exhausted => "_log_output_budget_exhausted" / "log_output_budget_exhausted",
    ];
    build: |p, ctx, _turn, _stored| {
        let finalize = get(p, "_wind_down_finalize")?;
        let c1 = ctx.clone();
        let transition = get(p, "_transition_event")?;
        let c2 = ctx.clone();
        let stop = get(p, "_message_stop")?;
        let c3 = ctx.clone();
        let log = get(p, "_log_output_budget_exhausted")?;
        let c4 = ctx.clone();
        Ok(Arc::new(tp::run_ceilings::RunCeilingsPolicy::new(tp::run_ceilings::RunCeilingsArgs {
            tool_call_budget_reached: hf::run_fn(ctx, get(p, "_tool_call_budget_reached")?),
            deadline_reached: hf::run_fn(ctx, get(p, "_deadline_reached")?),
            has_terminal_tool_result: hf::run_fn(ctx, get(p, "_has_terminal_tool_result")?),
            has_final_answer: hf::run_fn(ctx, get(p, "_has_final_answer")?),
            enter_wind_down: hf::wind_down(ctx, get(p, "_enter_wind_down")?, None),
            wind_down_budget: hf::wind_down_budget(ctx, get(p, "_wind_down_budget")?),
            llm_terminal: hf::llm_terminal(ctx, get(p, "_llm_terminal")?),
            precondition_exhausted: hf::run_fn(ctx, get(p, "_precondition_exhausted")?),
            precondition_terminal: hf::source(ctx, get(p, "_precondition_terminal")?),
            wind_down_armed: hf::run_fn(ctx, get(p, "_wind_down_armed")?),
            wind_down_finalize: Arc::new(move |cx: &CallCx, _: &dyn TurnState| {
                c1.call(cx, &finalize, c1.args(), c1.maybe_event())
            }),
            pair_orphans: hf::appender(ctx, get(p, "_pair_orphans")?),
            transition_event: Arc::new(
                move |cx: &CallCx, _: &dyn TurnState, from: LoopState, to: LoopState, reason: &str| {
                    event_call(&c2, cx, &transition, |a| a.pos(from).pos(to).kw("reason", reason.to_owned()))
                },
            ),
            message_stop: Arc::new(move |cx: &CallCx, _: &dyn TurnState, stop_reason: &str| {
                event_call(&c3, cx, &stop, |a| a.pos(stop_reason.to_owned()))
            }),
            log_output_budget_exhausted: Arc::new(
                move |cx: &CallCx, _: &dyn TurnState, spent: i64, budget: i64, index: i64| {
                    c4.call(cx, &log, c4.args().pos(spent).pos(budget).pos(index), Box::new(|_, _| Ok(())))
                },
            ),
        })))
    };
}

// ---- TruncatedToolCallRecoveryPolicy ---------------------------------------------------

policy_class! {
    PyTruncatedToolCallRecoveryPolicy = "TruncatedToolCallRecoveryPolicy" in "protocore.runtime.turn_policies.truncated_tool_call";
    name: tp::truncated_tool_call::TruncatedToolCallRecoveryPolicy::NAME;
    coordinates: &tp::truncated_tool_call::TruncatedToolCallRecoveryPolicy::COORDINATES;
    steps: ["_teach_one", "_dispatch_the_rest"];
    signature: "self, *, recoveries, llm_terminal, dispatch, admit, carry_message_calls, release_message_calls, park, parked_event, result_is_terminal, pair_orphans, recovery_result_event";
    fields: [
        recoveries => "_recoveries" / "recoveries",
        llm_terminal => "_llm_terminal" / "llm_terminal",
        dispatch => "_dispatch" / "dispatch",
        admit => "_admit" / "admit",
        carry_message_calls => "_carry_message_calls" / "carry_message_calls",
        release_message_calls => "_release_message_calls" / "release_message_calls",
        park => "_park" / "park",
        parked_event => "_parked_event" / "parked_event",
        result_is_terminal => "_result_is_terminal" / "result_is_terminal",
        pair_orphans => "_pair_orphans" / "pair_orphans",
        recovery_result_event => "_recovery_result_event" / "recovery_result_event",
    ];
    build: |p, ctx, _turn, _stored| {
        let result = get(p, "_recovery_result_event")?;
        let c2 = ctx.clone();
        Ok(Arc::new(tp::truncated_tool_call::TruncatedToolCallRecoveryPolicy::new(
            tp::truncated_tool_call::TruncatedToolCallArgs {
                recoveries: hf::counter(ctx, &obj(p, "_recoveries")?)?,
                llm_terminal: hf::llm_terminal(ctx, get(p, "_llm_terminal")?),
                dispatch: hf::dispatcher(ctx, get(p, "_dispatch")?),
                admit: hf::calls_fn(ctx, get(p, "_admit")?),
                carry_message_calls: hf::appender(ctx, get(p, "_carry_message_calls")?),
                release_message_calls: hf::appender(ctx, get(p, "_release_message_calls")?),
                park: hf::parker(ctx, get(p, "_park")?),
                parked_event: hf::parked_event(ctx, get(p, "_parked_event")?),
                result_is_terminal: hf::result_is_terminal(ctx, get(p, "_result_is_terminal")?),
                pair_orphans: hf::appender(ctx, get(p, "_pair_orphans")?),
                recovery_result_event: Arc::new(
                    move |cx: &CallCx, _: &dyn TurnState, call_id: &str, message: &str| {
                        event_call(&c2, cx, &result, |a| a.pos(call_id.to_owned()).pos(message.to_owned()))
                    },
                ),
            },
        )))
    };
}

// ---- OutputCapRecoveryPolicy ------------------------------------------------------------

/// `TruncationSalvage` of the host: each field a callable.
fn salvage(ctx: &HostCtx, s: &Bound<'_, PyAny>) -> PyResult<tp::output_cap::TruncationSalvage> {
    let land = hf::member(s, "land_partial")?;
    let c1 = ctx.clone();
    Ok(tp::output_cap::TruncationSalvage {
        state_path: hf::call_fn(ctx, hf::member(s, "state_path")?),
        partial_content: hf::partial_content(ctx, hf::member(s, "partial_content")?),
        land_partial: tp::output_cap::land_partial(
            move |cx: &CallCx,
                  _: &dyn TurnState,
                  call: &ToolCall,
                  partial: &str,
                  out: &mut dyn EventSink| {
                let ctx = c1.clone();
                let f = land.clone();
                let args = ctx.args().pos(hf::call_arg(call)).pos(partial.to_owned());
                Box::pin(async move { ctx.source(cx, &f, args, out).await })
                    as BoxFuture<'_, PolicyResult>
            },
        ),
        recovery_text: hf::calls_fn(ctx, hf::member(s, "recovery_text")?),
        is_content_mutation: hf::call_fn(ctx, hf::member(s, "is_content_mutation")?),
        paths: hf::calls_fn(ctx, hf::member(s, "paths")?),
        driver_enabled: hf::run_fn(ctx, hf::member(s, "driver_enabled")?),
        chunkable_names: hf::names_fn(ctx, hf::member(s, "chunkable_names")?),
        note_truncated: hf::maybe_str_appender(ctx, hf::member(s, "note_truncated")?),
        register_turn: hf::appender(ctx, hf::member(s, "register_turn")?),
    })
}

policy_class! {
    PyOutputCapRecoveryPolicy = "OutputCapRecoveryPolicy" in "protocore.runtime.turn_policies.output_cap";
    name: tp::output_cap::OutputCapRecoveryPolicy::NAME;
    coordinates: &tp::output_cap::OutputCapRecoveryPolicy::COORDINATES;
    steps: ["_cut_mid_prose", "_cut_mid_call", "_is_fan_out", "_close_fan_out", "_salvageable", "_dispatch_the_siblings", "_land_the_partials", "_exhausted"];
    signature: "self, *, recoveries, salvage, dispatch, admit, wound_down, hold_message_calls, release_message_calls, park, parked_event, result_is_terminal, pair_orphans, recovery_result_event, wind_down, wind_down_budget, pin_backstop, llm_terminal, state_event";
    fields: [
        recoveries => "_recoveries" / "recoveries",
        salvage => "_salvage" / "salvage",
        dispatch => "_dispatch" / "dispatch",
        admit => "_admit" / "admit",
        wound_down => "_wound_down" / "wound_down",
        hold_message_calls => "_hold_message_calls" / "hold_message_calls",
        release_message_calls => "_release_message_calls" / "release_message_calls",
        park => "_park" / "park",
        parked_event => "_parked_event" / "parked_event",
        result_is_terminal => "_result_is_terminal" / "result_is_terminal",
        pair_orphans => "_pair_orphans" / "pair_orphans",
        recovery_result_event => "_recovery_result_event" / "recovery_result_event",
        wind_down => "_wind_down" / "wind_down",
        wind_down_budget => "_wind_down_budget" / "wind_down_budget",
        pin_backstop => "_pin_backstop" / "pin_backstop",
        llm_terminal => "_llm_terminal" / "llm_terminal",
        state_event => "_state_event" / "state_event",
    ];
    build: |p, ctx, _turn, _stored| {
        let state = get(p, "_state_event")?;
        let result = get(p, "_recovery_result_event")?;
        let c1 = ctx.clone();
        let c2 = ctx.clone();
        let c3 = ctx.clone();
        let request_mode = HostFn::new(&crate::bind::leaves::facade_attr(
            p.py(),
            "protocore.runtime.forced_terminal",
            "request_mode",
        )?);
        Ok(Arc::new(tp::output_cap::OutputCapRecoveryPolicy::new(tp::output_cap::OutputCapArgs {
            recoveries: hf::counter(ctx, &obj(p, "_recoveries")?)?,
            salvage: salvage(ctx, &obj(p, "_salvage")?)?,
            dispatch: hf::dispatcher(ctx, get(p, "_dispatch")?),
            admit: hf::calls_fn(ctx, get(p, "_admit")?),
            wound_down: hf::calls_fn(ctx, get(p, "_wound_down")?),
            hold_message_calls: hf::appender(ctx, get(p, "_hold_message_calls")?),
            release_message_calls: hf::appender(ctx, get(p, "_release_message_calls")?),
            park: hf::parker(ctx, get(p, "_park")?),
            parked_event: hf::parked_event(ctx, get(p, "_parked_event")?),
            result_is_terminal: hf::result_is_terminal(ctx, get(p, "_result_is_terminal")?),
            pair_orphans: hf::appender(ctx, get(p, "_pair_orphans")?),
            recovery_result_event: Arc::new(
                move |cx: &CallCx, _: &dyn TurnState, call_id: &str, message: &str| {
                    event_call(&c3, cx, &result, |a| a.pos(call_id.to_owned()).pos(message.to_owned()))
                },
            ),
            wind_down: hf::wind_down(ctx, get(p, "_wind_down")?, None),
            wind_down_budget: hf::wind_down_budget(ctx, get(p, "_wind_down_budget")?),
            pin_backstop: hf::appender(ctx, get(p, "_pin_backstop")?),
            llm_terminal: hf::llm_terminal(ctx, get(p, "_llm_terminal")?),
            state_event: Arc::new(
                move |cx: &CallCx, _: &dyn TurnState, payload: serde_json::Map<String, serde_json::Value>| {
                    event_call(&c1, cx, &state, |a| a.pos(payload))
                },
            ),
            // `_forced_terminal.request_mode(turn.engine) is not None`.
            forcing_request_open: Arc::new(move |cx: &CallCx, _: &dyn TurnState| {
                c2.call(cx, &request_mode, c2.args(), Box::new(|_, value| Ok(!value.is_none())))
            }),
        })))
    };
}

// ---- ProviderFailurePolicy ----------------------------------------------------------

fn optional(p: &Bound<'_, PyAny>, name: &str) -> PyResult<Option<HostFn>> {
    let value = p.getattr(name)?;
    Ok((!value.is_none()).then(|| HostFn::new(&value)))
}

/// The `stored_stream_error` a policy writes, kept for the turn.
fn store_into(stored: &Stored) -> tp::provider_failure::StoreStreamError {
    let stored = stored.clone();
    Arc::new(move |error: PortError, kind: String| {
        stored.with(|slot| *slot = Some((error, kind)));
    })
}

policy_class! {
    PyProviderFailurePolicy = "ProviderFailurePolicy" in "protocore.runtime.turn_policies.provider_failure";
    name: tp::provider_failure::ProviderFailurePolicy::NAME;
    coordinates: &tp::provider_failure::ProviderFailurePolicy::COORDINATES;
    steps: ["_stored_failure_is_the_outcome", "_shrink_the_request", "_recover", "_retry_in_place", "_terminal", "_crash"];
    signature: "self, *, advance_chain, context_overflow, has_preserved_answer, has_terminal_tool_result, has_final_answer, produced_output, preserved_finish, wind_down, wind_down_budget, llm_terminal, fallback_event, retry_event, commit_usage, backoff, may_retry, await_backoff, retries, log_crash, log_failure, model_changed_event=None, current_rung=None, draw_retry=None";
    fields: [
        advance_chain => "_advance_chain" / "advance_chain",
        context_overflow => "_context_overflow" / "context_overflow",
        has_preserved_answer => "_has_preserved_answer" / "has_preserved_answer",
        has_terminal_tool_result => "_has_terminal_tool_result" / "has_terminal_tool_result",
        has_final_answer => "_has_final_answer" / "has_final_answer",
        produced_output => "_produced_output" / "produced_output",
        preserved_finish => "_preserved_finish" / "preserved_finish",
        wind_down => "_wind_down" / "wind_down",
        wind_down_budget => "_wind_down_budget" / "wind_down_budget",
        llm_terminal => "_llm_terminal" / "llm_terminal",
        fallback_event => "_fallback_event" / "fallback_event",
        retry_event => "_retry_event" / "retry_event",
        commit_usage => "_commit_usage" / "commit_usage",
        backoff => "_backoff" / "backoff",
        may_retry => "_may_retry" / "may_retry",
        await_backoff => "_await_backoff" / "await_backoff",
        retries => "_retries" / "retries",
        log_crash => "_log_crash" / "log_crash",
        log_failure => "_log_failure" / "log_failure",
        model_changed_event => "_model_changed_event" / "model_changed_event",
        current_rung => "_current_rung" / "current_rung",
        draw_retry => "_draw_retry" / "draw_retry",
    ];
    build: provider_failure;
}

fn provider_failure(
    p: &Bound<'_, PyAny>,
    ctx: &HostCtx,
    turn: &TurnContext,
    stored: &Stored,
) -> PyResult<Arc<dyn NativeTurnPolicy>> {
    let advance = get(p, "_advance_chain")?;
    let c_adv = ctx.clone();
    let overflow = get(p, "_context_overflow")?;
    let c_over = ctx.clone();
    let preserved = get(p, "_preserved_finish")?;
    let c_pres = ctx.clone();
    let fallback = get(p, "_fallback_event")?;
    let c_fall = ctx.clone();
    let retry = get(p, "_retry_event")?;
    let c_retry = ctx.clone();
    let commit = get(p, "_commit_usage")?;
    let c_commit = ctx.clone();
    let backoff = get(p, "_backoff")?;
    let c_backoff = ctx.clone();
    let wait = get(p, "_await_backoff")?;
    let c_wait = ctx.clone();
    let logger = |name: &str| -> PyResult<tp::provider_failure::ErrorLogger> {
        let f = get(p, name)?;
        let ctx = ctx.clone();
        Ok(Arc::new(
            move |cx: &CallCx, _: &dyn TurnState, error: &PortError| {
                ctx.call(cx, &f, ctx.args().pos(exc(error)), Box::new(|_, _| Ok(())))
            },
        ))
    };
    let model_changed_event = optional(p, "_model_changed_event")?.map(|f| {
        let ctx = ctx.clone();
        Arc::new(
            move |cx: &CallCx, _: &dyn TurnState, change: tp::provider_failure::ModelChange<'_>| {
                event_call(&ctx, cx, &f, |a| {
                    a.pos(change.left.to_owned())
                        .pos(change.advanced_to.to_owned())
                        .kw("reason", change.reason.to_owned())
                        .kw("exc", exc(change.exc))
                        .kw("error_class", change.error_class.to_owned())
                })
            },
        ) as tp::provider_failure::ModelChangeAnnouncer
    });
    Ok(Arc::new(tp::provider_failure::ProviderFailurePolicy::new(
        tp::provider_failure::ProviderFailureArgs {
            advance_chain: Arc::new(
                move |cx: &CallCx, _: &dyn TurnState, error: &PortError, kind: &str| {
                    let ctx = c_adv.clone();
                    let f = advance.clone();
                    let args = ctx.args().pos(exc(error)).kw("kind", kind.to_owned());
                    protocore::ports::native(async move {
                        ctx.awaited(cx, &f, args, crate::rt::callable::from_host::<String>())
                            .await
                    })
                },
            ),
            context_overflow: Arc::new(
                move |cx: &CallCx,
                      _: &dyn TurnState,
                      error: &PortError,
                      out: &mut dyn EventSink| {
                    let ctx = c_over.clone();
                    let f = overflow.clone();
                    let args = ctx.args().pos(exc(error));
                    Box::pin(async move { ctx.source(cx, &f, args, out).await })
                        as BoxFuture<'_, PolicyResult>
                },
            ),
            has_preserved_answer: hf::run_fn(ctx, get(p, "_has_preserved_answer")?),
            has_terminal_tool_result: hf::run_fn(ctx, get(p, "_has_terminal_tool_result")?),
            has_final_answer: hf::run_fn(ctx, get(p, "_has_final_answer")?),
            produced_output: hf::run_fn(ctx, get(p, "_produced_output")?),
            preserved_finish: Arc::new(
                move |cx: &CallCx, _: &dyn TurnState, reason: &str, out: &mut dyn EventSink| {
                    let ctx = c_pres.clone();
                    let f = preserved.clone();
                    let args = ctx.args().kw("reason", reason.to_owned());
                    Box::pin(async move { ctx.source(cx, &f, args, out).await })
                        as BoxFuture<'_, PolicyResult>
                },
            ),
            wind_down: hf::wind_down(ctx, get(p, "_wind_down")?, turn.stream_error.clone()),
            wind_down_budget: hf::wind_down_budget(ctx, get(p, "_wind_down_budget")?),
            llm_terminal: hf::llm_terminal(ctx, get(p, "_llm_terminal")?),
            fallback_event: Arc::new(
                move |cx: &CallCx,
                      _: &dyn TurnState,
                      advanced_to: &str,
                      error: &PortError,
                      kind: Option<&str>| {
                    event_call(&c_fall, cx, &fallback, |a| {
                        a.pos(advanced_to.to_owned())
                            .pos(exc(error))
                            .pos(kind.map(str::to_owned))
                    })
                },
            ),
            retry_event: Arc::new(
                move |cx: &CallCx,
                      _: &dyn TurnState,
                      kind: &str,
                      attempt: i64,
                      delay: f64,
                      error: &PortError| {
                    event_call(&c_retry, cx, &retry, |a| {
                        a.pos(kind.to_owned())
                            .pos(attempt)
                            .pos(delay)
                            .pos(exc(error))
                    })
                },
            ),
            commit_usage: Arc::new(
                move |cx: &CallCx,
                      _: &dyn TurnState,
                      kind: &str,
                      input: i64,
                      output: i64,
                      success: bool| {
                    let args = c_commit
                        .args()
                        .kw("kind", kind.to_owned())
                        .kw("input_tokens", input)
                        .kw("output_tokens", output)
                        .kw("success", success);
                    c_commit.call(cx, &commit, args, c_commit.maybe_event())
                },
            ),
            // `backoff(engine.rc, attempt, exc)`: the host's `rc`.
            backoff: Arc::new(move |_rc, attempt: i64, error: &PortError| {
                let run = c_backoff.run.clone();
                let args = Args::new()
                    .pos(Lazy::new(move |py| {
                        Ok(run.to_host(py)?.bind(py).getattr("rc")?.unbind())
                    }))
                    .pos(attempt)
                    .pos(exc(error));
                c_backoff.detached::<f64>(&backoff, args, 0.0)
            }),
            may_retry: hf::run_fn(ctx, get(p, "_may_retry")?),
            await_backoff: Arc::new(move |cx: &CallCx, _: &dyn TurnState, delay: f64| {
                let ctx = c_wait.clone();
                let f = wait.clone();
                let args = ctx.args().pos(delay);
                protocore::ports::native(async move {
                    ctx.awaited(cx, &f, args, Box::new(|_, _| Ok(()))).await
                })
            }),
            retries: hf::counter(ctx, &obj(p, "_retries")?)?,
            log_crash: logger("_log_crash")?,
            log_failure: logger("_log_failure")?,
            store_stream_error: store_into(stored),
            error_reader: Arc::new(protocore::runtime::loop_strategies::llm_error_of),
            model_changed_event,
            current_rung: optional(p, "_current_rung")?.map(|f| hf::run_fn::<String>(ctx, f)),
            draw_retry: optional(p, "_draw_retry")?.map(|f| hf::run_fn::<bool>(ctx, f)),
        },
    )))
}

/// Register the classes.
pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    fn add<T: NativeClass + pyo3::PyClass>(m: &Bound<'_, PyModule>) -> PyResult<()> {
        let ns = namespace::module(m, T::FACADE_MODULE)?;
        ns.add_class::<T>()?;
        let names: Vec<&str> = T::coordinates().iter().map(|c| c.as_str()).collect();
        super::class_coordinates::install(
            &m.py().get_type::<T>(),
            Box::leak(names.into_boxed_slice()),
        )
    }
    add::<PyCancellationPolicy>(m)?;
    add::<PyTerminalToolFinishPolicy>(m)?;
    add::<PyLongFileConvergencePolicy>(m)?;
    add::<PyStreamLoopGuardPolicy>(m)?;
    add::<PyAnswerFloorPolicy>(m)?;
    add::<PyEmptyCompletionGuardPolicy>(m)?;
    add::<PyEmptyModelTurnPolicy>(m)?;
    add::<PyRunCeilingsPolicy>(m)?;
    add::<PyTruncatedToolCallRecoveryPolicy>(m)?;
    add::<PyOutputCapRecoveryPolicy>(m)?;
    add::<PyProviderFailurePolicy>(m)?;
    Ok(())
}
