// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `TurnContext` (`contracts/turn_policy.py:253`) as the host's policy
//! receives it.
//!
//! The crate shares `flags` and `outcome` with the loop through cells; the
//! host's policy writes `turn.flags.x = ...` and `turn.outcome.directive =
//! ...` on the dataclasses of the facade. The consultation hands it
//! dataclasses made from the cells' current values, and when the policy's
//! event source ends (or fails, or is closed) what it left in them is
//! written back into the cells, which is what the loop reads next.
//! `turn.engine` is the engine object of the turn's drive.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use protocore::contracts::turn_policy::{
    TurnContext, TurnDirective, TurnFlags, TurnFlagsCell, TurnOutcomeCell, TurnPolicyOutcome,
};
use protocore::contracts::types::ToolCall;
use protocore::exec::cancel::Interruptible;
use protocore::exec::lock::{Level, LevelLock};
use protocore::ports::contract::TurnEvent;
use protocore::ports::drive::{CallCx, DriveId, PortStream};
use protocore::ports::{PortError, PortFuture};
use pyo3::prelude::*;
use pyo3::types::{PyCFunction, PyDict, PyList, PyTuple};

use crate::bind::policies::turn_engine;
use crate::compat::convert::{
    ArgValue, ToHost, enum_to_host, enum_value, facade_class, model_from_host, model_to_host,
};
use crate::rt::gil::py_enter;
use crate::rt::host_error::{port_error_from_py, port_error_into_py};
use crate::surface::unbuilt::UnbuiltError;

const MODULE: &str = "protocore.contracts.turn_policy";
const TOOL_CALL: &str = "protocore.contracts.types.ToolCall";

/// The dataclasses the policy was handed, to read back.
struct Handed {
    flags: Py<PyAny>,
    outcome: Py<PyAny>,
}

/// The turn as the argument of `apply(turn)`; the dataclasses made are
/// left in `handed` for [`Writeback`].
pub(crate) struct TurnArg {
    turn: TurnContext,
    drive: DriveId,
    handed: Arc<LevelLock<Option<Handed>>>,
}

impl TurnArg {
    pub(crate) fn new(turn: TurnContext, drive: DriveId) -> (Self, Writeback) {
        let handed = Arc::new(LevelLock::new(Level::Cell, None));
        let write = Writeback {
            flags: turn.flags.clone(),
            outcome: turn.outcome.clone(),
            handed: handed.clone(),
        };
        (
            Self {
                turn,
                drive,
                handed,
            },
            write,
        )
    }
}

fn tool_calls_to_host(py: Python<'_>, calls: &[ToolCall]) -> PyResult<Py<PyAny>> {
    let out = PyList::empty(py);
    for call in calls {
        out.append(model_to_host(py, TOOL_CALL, call)?)?;
    }
    Ok(out.into_any().unbind())
}

fn error_to_host(py: Python<'_>, error: &PortError) -> Py<PyAny> {
    port_error_into_py(py, error).into_value(py).into_any()
}

impl ArgValue for TurnArg {
    fn make(self: Box<Self>, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let Self {
            turn,
            drive,
            handed,
        } = *self;
        let engine = turn_engine::engine_of(py, drive)?.ok_or_else(|| {
            UnbuiltError::new_err(
                "a turn policy of the host is consulted outside the drive of engine.run: the \
                 engine object it is handed is not at hand",
            )
        })?;
        let flags = turn.flags.snapshot();
        let flags_kw = PyDict::new(py);
        flags_kw.set_item("assistant_message_idx", flags.assistant_message_idx)?;
        flags_kw.set_item("terminal_yielded", flags.terminal_yielded)?;
        flags_kw.set_item("backstop_armed", flags.backstop_armed)?;
        flags_kw.set_item("message_closed", flags.message_closed)?;
        flags_kw.set_item("approval_pending", flags.approval_pending)?;
        flags_kw.set_item("terminal_tool_completed", flags.terminal_tool_completed)?;
        flags_kw.set_item("terminal_nudge_used", flags.terminal_nudge_used)?;
        let flags_py =
            facade_class(py, &format!("{MODULE}.TurnFlags"))?.call((), Some(&flags_kw))?;

        let outcome = turn.outcome.snapshot();
        let outcome_kw = PyDict::new(py);
        outcome_kw.set_item(
            "directive",
            enum_to_host(
                py,
                &format!("{MODULE}.TurnDirective"),
                outcome.directive.as_str(),
            )?,
        )?;
        outcome_kw.set_item("extra_turn", outcome.extra_turn)?;
        outcome_kw.set_item("turn_budget", outcome.turn_budget)?;
        outcome_kw.set_item("rebuild_context", outcome.rebuild_context)?;
        outcome_kw.set_item("reason", outcome.reason)?;
        match &outcome.tool_calls {
            Some(calls) => outcome_kw.set_item("tool_calls", tool_calls_to_host(py, calls)?)?,
            None => outcome_kw.set_item("tool_calls", py.None())?,
        }
        let outcome_py = facade_class(py, &format!("{MODULE}.TurnPolicyOutcome"))?
            .call((), Some(&outcome_kw))?;

        let kw = PyDict::new(py);
        let engine_kept = engine.clone().unbind();
        kw.set_item("engine", engine)?;
        kw.set_item("flags", &flags_py)?;
        kw.set_item("coordinate", turn.coordinate.to_host(py)?)?;
        kw.set_item("outcome", &outcome_py)?;
        kw.set_item("text_emitted", turn.text_emitted)?;
        kw.set_item("reasoning_emitted", turn.reasoning_emitted)?;
        kw.set_item("terminal_tool_finished", turn.terminal_tool_finished)?;
        kw.set_item("turn_budget", turn.turn_budget)?;
        if let Some((error, kind)) = &turn.stored_stream_error {
            kw.set_item("stored_stream_error", (error_to_host(py, error), kind))?;
        }
        kw.set_item("tool_calls_pending", turn.tool_calls_pending)?;
        kw.set_item(
            "pending_tool_calls",
            tool_calls_to_host(py, &turn.pending_tool_calls)?,
        )?;
        kw.set_item("finish_reason", &turn.finish_reason)?;
        kw.set_item("stream_cut_reason", &turn.stream_cut_reason)?;
        if let Some(error) = &turn.stream_error {
            kw.set_item("stream_error", error_to_host(py, error))?;
        }
        kw.set_item("reasoning_chars", turn.reasoning_chars)?;
        kw.set_item("tool_results_ready", turn.tool_results_ready)?;
        if let Some(record) = turn.record_partial_attempt.clone() {
            let call = PyCFunction::new_closure(py, None, None, move |args, _kw| {
                record()
                    .map_err(|error| crate::rt::host_error::port_error_into_py(args.py(), &error))
            })?;
            kw.set_item("record_partial_attempt", call)?;
        }
        if turn.cancel_checkpoint.is_some() {
            // `partial(_cancel_checkpoint, engine, flags, policies)`: the
            // checkpoint of the pin over the very flags the policy was
            // handed, so what it sets (`terminal_yielded`) is read back with
            // the rest, and over the set the turn consults.
            let (engine, flags) = (engine_kept, flags_py.clone().unbind());
            let call = PyCFunction::new_closure(py, None, None, move |args, _kw| {
                let py = args.py();
                let query = py.import("protocore.runtime.query")?;
                let engine = engine.bind(py);
                let policies = query.getattr("_effective_policies")?.call1((engine,))?;
                Ok::<Py<PyAny>, PyErr>(
                    query
                        .getattr("_cancel_checkpoint")?
                        .call1((engine, flags.bind(py), policies))?
                        .unbind(),
                )
            })?;
            kw.set_item("cancel_checkpoint", call)?;
        }
        if let Some(guard) = turn.stream_repeat_guard.clone() {
            let call = PyCFunction::new_closure(py, None, None, move |args, _kw| {
                let py = args.py();
                match guard() {
                    Some((text, count)) => Ok::<Py<PyAny>, PyErr>(
                        PyTuple::new(
                            py,
                            [
                                text.into_pyobject(py)?.into_any(),
                                count.into_pyobject(py)?.into_any(),
                            ],
                        )?
                        .into_any()
                        .unbind(),
                    ),
                    None => Ok(py.None()),
                }
            })?;
            kw.set_item("stream_repeat_guard", call)?;
        }
        kw.set_item("dispatched_tools", turn.dispatched_tools)?;
        let made = facade_class(py, &format!("{MODULE}.TurnContext"))?.call((), Some(&kw))?;
        handed.with(|slot| {
            *slot = Some(Handed {
                flags: flags_py.unbind(),
                outcome: outcome_py.unbind(),
            })
        });
        Ok(made.unbind())
    }
}

/// What the policy left in its dataclasses, put back into the cells.
#[derive(Clone)]
pub(crate) struct Writeback {
    flags: TurnFlagsCell,
    outcome: TurnOutcomeCell,
    handed: Arc<LevelLock<Option<Handed>>>,
}

impl Writeback {
    fn read(&self, py: Python<'_>) -> PyResult<Option<(TurnFlags, TurnPolicyOutcome)>> {
        let Some((flags, outcome)) = self.handed.with(|slot| {
            slot.as_ref()
                .map(|h| (h.flags.clone_ref(py), h.outcome.clone_ref(py)))
        }) else {
            return Ok(None);
        };
        let flags = flags.bind(py);
        let read_flags = TurnFlags {
            assistant_message_idx: flags.getattr("assistant_message_idx")?.extract()?,
            terminal_yielded: flags.getattr("terminal_yielded")?.is_truthy()?,
            backstop_armed: flags.getattr("backstop_armed")?.is_truthy()?,
            message_closed: flags.getattr("message_closed")?.is_truthy()?,
            approval_pending: flags.getattr("approval_pending")?.is_truthy()?,
            terminal_tool_completed: flags.getattr("terminal_tool_completed")?.is_truthy()?,
            terminal_nudge_used: flags.getattr("terminal_nudge_used")?.is_truthy()?,
        };
        let outcome = outcome.bind(py);
        let directive: TurnDirective = enum_value(&outcome.getattr("directive")?)?
            .parse()
            .map_err(pyo3::exceptions::PyValueError::new_err)?;
        let budget = outcome.getattr("turn_budget")?;
        let calls = outcome.getattr("tool_calls")?;
        let read_outcome = TurnPolicyOutcome {
            directive,
            extra_turn: outcome.getattr("extra_turn")?.is_truthy()?,
            turn_budget: if budget.is_none() {
                None
            } else {
                Some(budget.extract()?)
            },
            rebuild_context: outcome.getattr("rebuild_context")?.is_truthy()?,
            reason: outcome.getattr("reason")?.extract()?,
            tool_calls: if calls.is_none() {
                None
            } else {
                Some(
                    calls
                        .try_iter()?
                        .map(|c| model_from_host::<ToolCall>(&c?, TOOL_CALL))
                        .collect::<PyResult<Vec<_>>>()?,
                )
            },
        };
        Ok(Some((read_flags, read_outcome)))
    }

    /// Put back what the policy left; an object it made unreadable is the
    /// policy's failure.
    fn apply(&self) -> Result<(), PortError> {
        let read = py_enter(|py| self.read(py).map_err(|e| port_error_from_py(py, e)))?;
        if let Some((flags, outcome)) = read {
            self.flags.with(|f| *f = flags);
            self.outcome.with(|o| *o = outcome);
        }
        Ok(())
    }
}

/// The policy's event source, writing the dataclasses back as it ends.
pub(crate) struct Synced {
    inner: Box<dyn PortStream<TurnEvent>>,
    write: Writeback,
}

impl Synced {
    pub(crate) fn new(inner: Box<dyn PortStream<TurnEvent>>, write: Writeback) -> Self {
        Self { inner, write }
    }
}

/// What runs once on the end of a future, seeing how it ended.
type AfterHook<'a, T> = Box<dyn FnOnce(&Result<T, PortError>) -> Result<(), PortError> + Send + 'a>;

/// `inner`, then `after` once on its end, whatever it was.
struct AfterNext<'a, T> {
    inner: PortFuture<'a, T>,
    after: Option<AfterHook<'a, T>>,
}

impl<T> Future for AfterNext<'_, T> {
    type Output = Result<T, PortError>;

    fn poll(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Self::Output> {
        match self.inner.as_mut().poll(cx) {
            Poll::Pending => Poll::Pending,
            Poll::Ready(out) => {
                let after = self.after.take();
                if let Some(after) = after {
                    // A failure to read the objects back replaces an ending
                    // that was not already a failure.
                    let wrote = after(&out);
                    if let (Ok(_), Err(error)) = (&out, wrote) {
                        return Poll::Ready(Err(error));
                    }
                }
                Poll::Ready(out)
            }
        }
    }
}

impl<T> Interruptible for AfterNext<'_, T> {
    fn interrupt(mut self: Pin<&mut Self>) {
        self.inner.as_mut().interrupt();
    }
}

impl PortStream<TurnEvent> for Synced {
    fn next<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, Option<TurnEvent>> {
        let write = self.write.clone();
        Box::pin(AfterNext {
            inner: self.inner.next(cx),
            after: Some(Box::new(move |out| match out {
                Ok(Some(_)) => Ok(()),
                _ => write.apply(),
            })),
        })
    }

    fn aclose<'a>(&'a mut self, cx: &CallCx) -> PortFuture<'a, ()> {
        let write = self.write.clone();
        Box::pin(AfterNext {
            inner: self.inner.aclose(cx),
            after: Some(Box::new(move |_| write.apply())),
        })
    }
}
