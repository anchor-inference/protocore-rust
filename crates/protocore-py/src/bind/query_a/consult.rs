// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The seams that consult a policy set the caller hands over
//! (`query.py:1078-1135`): `_cancel_checkpoint` and
//! `_complete_via_terminal_tool` are async generators over
//! `policies.apply(turn)` of the host's set - `_CORE_TURN_POLICIES`, a merged
//! set (`_effective_policies`) or the host's own registry - and
//! `_finalise_or_verify_first` is a coroutine over the pre-terminal
//! self-verify. What each decides after the consultation is the crate's
//! (`finish_taken_over`, the directive the policies answered).

use pyo3::exceptions::PyStopAsyncIteration;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict};

use super::common::MODULE;
use crate::bind::leaves::coro::{NativeCoroutine, Ready};
use crate::bind::leaves::facade_attr;
use crate::bind::stream::driven::{Machine, Next, coroutine};

const CONTRACT: &str = "protocore.contracts.turn_policy";

#[derive(Clone, Copy, PartialEq, Eq)]
enum Seam {
    /// `_cancel_checkpoint`: an `end_turn` sets `flags.terminal_yielded`.
    CancelCheckpoint,
    /// `_complete_via_terminal_tool`: `_finish_taken_over(turn)`.
    TerminalToolFinish,
}

impl Seam {
    fn coordinate(self) -> &'static str {
        match self {
            Seam::CancelCheckpoint => "cancel_checkpoint",
            Seam::TerminalToolFinish => "terminal_tool_finish",
        }
    }

    fn qualname(self) -> &'static str {
        match self {
            Seam::CancelCheckpoint => "_cancel_checkpoint",
            Seam::TerminalToolFinish => "_complete_via_terminal_tool",
        }
    }
}

/// The async iterator of one consultation.
#[pyclass(name = "_consultation", module = "protocore.runtime.query")]
pub(super) struct PyConsultation {
    seam: Seam,
    engine: Py<PyAny>,
    flags: Py<PyAny>,
    policies: Py<PyAny>,
    /// The turn's context, made at the first step.
    turn: Option<Py<PyAny>>,
    /// `policies.apply(turn)`, opened at the first step.
    events: Option<Py<PyAny>>,
    done: bool,
}

crate::gc::gc_class!(PyConsultation {
    traverse: [engine, flags, policies, turn, events],
    clear: [turn, events]
});

struct ConsultNext {
    it: Py<PyConsultation>,
}

fn builtin<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    py.import("builtins")?.getattr(name)
}

impl ConsultNext {
    fn end(&self, py: Python<'_>) {
        let mut this = self.it.bind(py).borrow_mut();
        this.done = true;
        this.events = None;
    }

    /// `turn = _turn_at(engine, flags, coordinate, ...)` and
    /// `async for event in policies.apply(turn)`.
    fn open(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let it = self.it.bind(py);
        let (seam, engine, flags, policies) = {
            let this = it.borrow();
            (
                this.seam,
                this.engine.clone_ref(py),
                this.flags.clone_ref(py),
                this.policies.clone_ref(py),
            )
        };
        let coordinate = facade_attr(py, CONTRACT, "TurnCoordinate")?.getattr(seam.coordinate())?;
        let kw = PyDict::new(py);
        if seam == Seam::TerminalToolFinish {
            kw.set_item("terminal_tool_finished", true)?;
        }
        let turn =
            facade_attr(py, MODULE, "_turn_at")?.call((engine, flags, coordinate), Some(&kw))?;
        let events =
            builtin(py, "aiter")?.call1((policies.bind(py).call_method1("apply", (&turn,))?,))?;
        let mut this = it.borrow_mut();
        this.turn = Some(turn.unbind());
        this.events = Some(events.clone().unbind());
        Ok(events.unbind())
    }

    /// What the seam does once the policies are through.
    fn after(&self, py: Python<'_>) -> PyResult<()> {
        let (seam, turn, flags) = {
            let this = self.it.bind(py).borrow();
            (
                this.seam,
                this.turn.as_ref().map(|t| t.clone_ref(py)),
                this.flags.clone_ref(py),
            )
        };
        let Some(turn) = turn else {
            return Ok(());
        };
        let turn = turn.bind(py);
        match seam {
            Seam::CancelCheckpoint => {
                let directive = turn.getattr("outcome")?.getattr("directive")?;
                let end_turn = facade_attr(py, CONTRACT, "TurnDirective")?.getattr("end_turn")?;
                if directive.is(&end_turn) {
                    flags.bind(py).setattr("terminal_yielded", true)?;
                }
                Ok(())
            }
            Seam::TerminalToolFinish => super::values::finish_taken_over_of(turn).map(|_| ()),
        }
    }
}

impl Machine for ConsultNext {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        let (done, events) = {
            let this = self.it.bind(py).borrow();
            (this.done, this.events.as_ref().map(|e| e.clone_ref(py)))
        };
        if done {
            return Err(PyStopAsyncIteration::new_err(()));
        }
        let events = match events {
            Some(events) => events,
            None => match self.open(py) {
                Ok(events) => events,
                Err(error) => {
                    self.end(py);
                    return Err(error);
                }
            },
        };
        Ok(Next::Await(
            builtin(py, "anext")?.call1((events,))?.unbind(),
        ))
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        match result {
            Ok(event) => Ok(Next::Return(event)),
            Err(error) if error.is_instance_of::<PyStopAsyncIteration>(py) => {
                self.end(py);
                self.after(py)?;
                Err(PyStopAsyncIteration::new_err(()))
            }
            Err(error) => {
                self.end(py);
                Err(error)
            }
        }
    }
}

/// `aclose()`: the consultation under way is closed with it.
struct CloseNext {
    events: Option<Py<PyAny>>,
}

impl Machine for CloseNext {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        match self.events.take() {
            Some(events) => match events.bind(py).getattr_opt("aclose")? {
                Some(aclose) => Ok(Next::Await(aclose.call0()?.unbind())),
                None => Ok(Next::Return(py.None())),
            },
            None => Ok(Next::Return(py.None())),
        }
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        result.map(|_| Next::Return(py.None()))
    }
}

#[pymethods]
impl PyConsultation {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        let qualname = slf.bind(py).borrow().seam.qualname();
        coroutine(py, qualname, ConsultNext { it: slf })
    }

    fn aclose(&mut self, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        let was_done = std::mem::replace(&mut self.done, true);
        let events = self.events.take();
        if was_done || events.is_none() {
            return NativeCoroutine::new(
                py,
                "_consultation.aclose",
                Ready::new(|py: Python<'_>| Ok(py.None())),
            );
        }
        coroutine(py, "_consultation.aclose", CloseNext { events })
    }
}

fn consultation(
    seam: Seam,
    engine: &Bound<'_, PyAny>,
    flags: &Bound<'_, PyAny>,
    policies: &Bound<'_, PyAny>,
) -> PyResult<Py<PyConsultation>> {
    Py::new(
        engine.py(),
        PyConsultation {
            seam,
            engine: engine.clone().unbind(),
            flags: flags.clone().unbind(),
            policies: policies.clone().unbind(),
            turn: None,
            events: None,
            done: false,
        },
    )
}

/// `async for event in _cancel_checkpoint(engine, flags, policies)`: the
/// caller reads `flags.terminal_yielded` afterwards.
#[pyfunction]
fn _cancel_checkpoint(
    engine: &Bound<'_, PyAny>,
    flags: &Bound<'_, PyAny>,
    policies: &Bound<'_, PyAny>,
) -> PyResult<Py<PyConsultation>> {
    consultation(Seam::CancelCheckpoint, engine, flags, policies)
}

/// `async for event in _complete_via_terminal_tool(engine, flags, policies)`.
#[pyfunction]
fn _complete_via_terminal_tool(
    engine: &Bound<'_, PyAny>,
    flags: &Bound<'_, PyAny>,
    policies: &Bound<'_, PyAny>,
) -> PyResult<Py<PyConsultation>> {
    consultation(Seam::TerminalToolFinish, engine, flags, policies)
}

/// `await _finalise_or_verify_first(engine, flags)`: `True` when the
/// corrective turn went in; otherwise `flags.terminal_tool_completed` is set
/// and `False`.
struct FinaliseOrVerify {
    engine: Py<PyAny>,
    flags: Py<PyAny>,
}

impl Machine for FinaliseOrVerify {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        Ok(Next::Await(
            facade_attr(py, MODULE, "_maybe_inject_pre_terminal_self_verify")?
                .call1((self.engine.bind(py),))?
                .unbind(),
        ))
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        if result?.bind(py).is_truthy()? {
            return Ok(Next::Return(
                PyBool::new(py, true).to_owned().into_any().unbind(),
            ));
        }
        self.flags
            .bind(py)
            .setattr("terminal_tool_completed", true)?;
        Ok(Next::Return(
            PyBool::new(py, false).to_owned().into_any().unbind(),
        ))
    }
}

#[pyfunction]
fn _finalise_or_verify_first(
    engine: &Bound<'_, PyAny>,
    flags: &Bound<'_, PyAny>,
) -> PyResult<Py<NativeCoroutine>> {
    coroutine(
        engine.py(),
        "_finalise_or_verify_first",
        FinaliseOrVerify {
            engine: engine.clone().unbind(),
            flags: flags.clone().unbind(),
        },
    )
}

pub(super) fn register(ns: &Bound<'_, PyModule>) -> PyResult<()> {
    for function in [
        wrap_pyfunction!(_cancel_checkpoint, ns)?,
        wrap_pyfunction!(_complete_via_terminal_tool, ns)?,
        wrap_pyfunction!(_finalise_or_verify_first, ns)?,
    ] {
        crate::bind::leaves::add_function(ns, MODULE, function)?;
    }
    Ok(())
}
