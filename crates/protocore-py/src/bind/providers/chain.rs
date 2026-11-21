// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.providers.chain` over `protocore::providers::chain`.
//!
//! The cursor and the walk of `advance` are the crate's [`ChainState`];
//! the binding asks the host's callables (`resting`, `window_of`,
//! `prompt_tokens`) and awaits the host's factories. `advance` is a native
//! coroutine: it waits for the chain's `asyncio.Lock`, walks, awaits a
//! factory by delegating to its `__await__` (so the host's event loop drives
//! it, cancellation included), and releases the lock however it ends.

use protocore::exec::lock::{Level, LevelLock};
use protocore::providers::chain::{self as core, ChainError, ChainState, RungSpec, Walk};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyTuple};

use super::support::{Delegated, Field, declare_dataclass, delegate, frozen_error};
use crate::bind::adapters::asyncdef::{AsyncMethod, Kind};
use crate::bind::leaves::coro::{Body, Input, NativeCoroutine, Step};
use crate::surface::namespace;

const MODULE: &str = "protocore.providers.chain";
const FIELDS: [&str; 6] = [
    "name",
    "model",
    "provider",
    "factory",
    "context_window",
    "max_output_tokens",
];

/// `ChainRung`, a frozen dataclass with slots.
#[pyclass(module = "protocore.providers.chain", name = "ChainRung", frozen)]
pub(crate) struct PyChainRung {
    given: [Py<PyAny>; 6],
}

crate::gc::gc_class!(PyChainRung { traverse: [given] });

impl PyChainRung {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.given.iter().map(|v| v.clone_ref(py)))
    }

    fn get<'py>(&self, py: Python<'py>, index: usize) -> Bound<'py, PyAny> {
        self.given[index].bind(py).clone()
    }

    fn optional_int(&self, py: Python<'_>, index: usize) -> PyResult<Option<i64>> {
        let value = self.get(py, index);
        if value.is_none() {
            Ok(None)
        } else {
            value.extract().map(Some)
        }
    }

    fn spec(&self, py: Python<'_>) -> PyResult<RungSpec> {
        Ok(RungSpec {
            name: self.get(py, 0).str()?.to_string(),
            model: self.get(py, 1).str()?.to_string(),
            built: !self.get(py, 2).is_none(),
            context_window: self.optional_int(py, 4)?,
            max_output_tokens: self.optional_int(py, 5)?,
        })
    }
}

#[pymethods]
impl PyChainRung {
    #[new]
    #[pyo3(signature = (name, model, provider = None, factory = None, context_window = None, max_output_tokens = None))]
    fn new(
        py: Python<'_>,
        name: Bound<'_, PyAny>,
        model: Bound<'_, PyAny>,
        provider: Option<Bound<'_, PyAny>>,
        factory: Option<Bound<'_, PyAny>>,
        context_window: Option<Bound<'_, PyAny>>,
        max_output_tokens: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let keep = |value: Option<Bound<'_, PyAny>>| value.map_or_else(|| py.None(), Bound::unbind);
        let has = |value: &Option<Bound<'_, PyAny>>| value.as_ref().is_some_and(|v| !v.is_none());
        ChainError::check_rung(&name.repr()?.to_string(), has(&provider), has(&factory))
            .map_err(|error| PyValueError::new_err(error.to_string()))?;
        Ok(Self {
            given: [
                name.unbind(),
                model.unbind(),
                keep(provider),
                keep(factory),
                keep(context_window),
                keep(max_output_tokens),
            ],
        })
    }

    #[getter]
    fn name(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[0].clone_ref(py)
    }

    #[getter]
    fn model(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[1].clone_ref(py)
    }

    #[getter]
    fn provider(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[2].clone_ref(py)
    }

    #[getter]
    fn factory(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[3].clone_ref(py)
    }

    #[getter]
    fn context_window(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[4].clone_ref(py)
    }

    #[getter]
    fn max_output_tokens(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[5].clone_ref(py)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_error(py, name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_error(py, name))
    }

    fn __richcmp__(
        slf: &Bound<'_, Self>,
        other: &Bound<'_, PyAny>,
        op: pyo3::basic::CompareOp,
    ) -> PyResult<Py<PyAny>> {
        let py = slf.py();
        if !other.get_type().is(slf.get_type()) {
            return Ok(py.NotImplemented());
        }
        let mine = slf.get().fields(py)?;
        let theirs = other.cast::<Self>()?.get().fields(py)?;
        let answer = match op {
            pyo3::basic::CompareOp::Eq => mine.eq(theirs)?,
            pyo3::basic::CompareOp::Ne => mine.ne(theirs)?,
            _ => return Ok(py.NotImplemented()),
        };
        Ok(PyBool::new(py, answer).to_owned().into_any().unbind())
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.fields(py)?.hash()
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let py = slf.py();
        let mut parts = Vec::new();
        for (name, value) in FIELDS.iter().zip(slf.get().given.iter()) {
            parts.push(format!("{name}={}", value.bind(py).repr()?));
        }
        Ok(format!(
            "{}({})",
            slf.get_type().qualname()?,
            parts.join(", ")
        ))
    }

    fn __reduce__<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        PyTuple::new(
            py,
            [slf.get_type().into_any(), slf.get().fields(py)?.into_any()],
        )
    }
}

/// `ListProviderChain`.
#[pyclass(
    module = "protocore.providers.chain",
    name = "ListProviderChain",
    frozen,
    subclass,
    dict,
    weakref
)]
pub(crate) struct PyListProviderChain {
    rungs: Py<PyTuple>,
    state: LevelLock<ChainState<Py<PyAny>>>,
    prompt_tokens: LevelLock<Option<Py<PyAny>>>,
    resting: Option<Py<PyAny>>,
    window_of: Option<Py<PyAny>>,
    advance_lock: Py<PyAny>,
}

crate::gc::gc_class!(PyListProviderChain {
    traverse: [rungs, prompt_tokens, resting, window_of, advance_lock]
});

impl PyListProviderChain {
    fn rung<'py>(&self, py: Python<'py>, index: usize) -> PyResult<Bound<'py, PyAny>> {
        self.rungs.bind(py).get_item(index)
    }

    /// `_unusable(rung)`: the host's callables asked with no native lock held.
    fn unusable(&self, py: Python<'_>, index: usize) -> PyResult<Option<String>> {
        let rung = self.rung(py, index)?;
        if let Some(resting) = &self.resting {
            let why = resting.bind(py).call1((&rung,))?;
            if why.is_truthy()? {
                return Ok(Some(why.str()?.to_string()));
            }
        }
        let native = rung.cast::<PyChainRung>()?.get();
        let own = native.get(py, 4);
        let discovered = match &self.window_of {
            Some(lookup) => lookup.bind(py).call1((&rung,))?,
            None => py.None().into_bound(py),
        };
        // `min` of the truthy windows.
        let mut window: Option<Bound<'_, PyAny>> = None;
        for candidate in [own, discovered] {
            if !candidate.is_truthy()? {
                continue;
            }
            window = Some(match window {
                Some(best) if best.le(&candidate)? => best,
                _ => candidate,
            });
        }
        let Some(window) = window else {
            return Ok(None);
        };
        let read = self
            .prompt_tokens
            .with(|slot| slot.as_ref().map(|p| p.clone_ref(py)));
        let prompt: i64 = match read {
            Some(read) => {
                let size = read.bind(py).call0()?;
                if size.is_truthy()? {
                    py.get_type::<pyo3::types::PyInt>()
                        .call1((size,))?
                        .extract()?
                } else {
                    0
                }
            }
            None => 0,
        };
        let reply = native.get(py, 5);
        let reply: i64 = if reply.is_truthy()? {
            py.get_type::<pyo3::types::PyInt>()
                .call1((reply,))?
                .extract()?
        } else {
            0
        };
        Ok(core::unusable(
            None,
            Some(window.extract()?),
            prompt,
            Some(reply),
        ))
    }
}

#[pymethods]
impl PyListProviderChain {
    /// `object.__setattr__`, except a private step or state of the pin's
    /// chain that the native one never reads: the write is
    /// `UnbuiltError` (`surface/unbuilt/overrides.rs`), not a value nothing
    /// reads. Native, so an assignment costs no Python frame. The class's
    /// `__setattr__` once the refusals are installed
    /// (`overrides::install_refusing_setattr`), a method rather than the
    /// slot, so `object.__setattr__` on an object of a subclass is the
    /// generic write on every interpreter, as on the pin.
    #[pyo3(name = "__protocore_refusing_setattr__")]
    fn refusing_setattr(
        slf: &Bound<'_, Self>,
        name: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        if let Ok(text) = name.extract::<&str>() {
            crate::surface::unbuilt::overrides::refuse_assignment(
                slf.as_any(),
                "protocore.providers.chain",
                "ListProviderChain",
                text,
            )?;
        }
        crate::rt::pyobj::generic_setattr(slf.as_any(), name, Some(value))
    }

    #[new]
    #[pyo3(signature = (rungs, *, prompt_tokens = None, resting = None, window_of = None))]
    fn new(
        py: Python<'_>,
        rungs: &Bound<'_, PyAny>,
        prompt_tokens: Option<Py<PyAny>>,
        resting: Option<Py<PyAny>>,
        window_of: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        let rungs = PyTuple::new(py, rungs.try_iter()?.collect::<PyResult<Vec<_>>>()?)?;
        let mut specs = Vec::new();
        for rung in rungs.iter() {
            specs.push(rung.cast::<PyChainRung>()?.get().spec(py)?);
        }
        let first = match rungs.iter().next() {
            Some(rung) => Some(rung.getattr("provider")?.unbind()),
            None => None,
        };
        let state = ChainState::new(specs, first)
            .map_err(|error| PyValueError::new_err(error.to_string()))?;
        Ok(Self {
            rungs: rungs.unbind(),
            state: LevelLock::new(Level::Cell, state),
            prompt_tokens: LevelLock::new(Level::Cell, prompt_tokens.filter(|p| !p.is_none(py))),
            resting: resting.filter(|r| !r.is_none(py)),
            window_of: window_of.filter(|w| !w.is_none(py)),
            advance_lock: py.import("asyncio")?.getattr("Lock")?.call0()?.unbind(),
        })
    }

    fn bind_prompt_size(&self, prompt_tokens: Py<PyAny>) {
        self.prompt_tokens.with(|slot| *slot = Some(prompt_tokens));
    }

    #[getter]
    fn position(&self) -> usize {
        self.state.with(|state| state.position())
    }

    #[getter]
    fn rungs(&self, py: Python<'_>) -> Py<PyTuple> {
        self.rungs.clone_ref(py)
    }

    fn current(&self, py: Python<'_>) -> Py<PyAny> {
        self.state.with(|state| state.current_ref().clone_ref(py))
    }

    fn current_model_name(&self) -> String {
        self.state
            .with(|state| state.current_model_name().to_owned())
    }

    fn attempted<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let attempted = self.state.with(|state| state.attempted());
        PyTuple::new(py, attempted)
    }
}

/// Where `advance` is.
enum Phase {
    Start,
    Locking(Py<PyAny>),
    Walking,
    Building(Py<PyAny>),
    Done,
}

/// The body of `advance(reason=...)`.
struct Advance {
    chain: Py<PyListProviderChain>,
    reason: String,
    walk: Option<Walk>,
    phase: Phase,
    locked: bool,
}

impl Advance {
    /// Release the chain's lock if this walk holds it.
    fn release(&mut self, py: Python<'_>) -> PyResult<()> {
        if std::mem::take(&mut self.locked) {
            self.chain
                .get()
                .advance_lock
                .bind(py)
                .call_method0("release")?;
        }
        Ok(())
    }

    /// A factory that raised an `Exception`: the rung is ruled out and the
    /// walk goes on.
    fn build_failed(&mut self, py: Python<'_>, error: PyErr) -> PyResult<()> {
        let chain = self.chain.get();
        let walk = self.walk.as_mut().expect("a walk is under way");
        let candidate = chain.state.with(|state| walk.candidate(state)).unwrap_or(0);
        let name = chain.rung(py, candidate)?.getattr("name")?;
        let text = error.value(py).str()?.to_string();
        crate::bind::leaves::facade_attr(py, MODULE, "_logger")?.call_method1(
            "warning",
            (
                "provider chain rung %s could not be built: %s",
                name,
                error.value(py),
            ),
        )?;
        let walk = self.walk.as_mut().expect("a walk is under way");
        chain
            .state
            .with(|state| walk.skip(state, core::build_failure(&text)));
        Ok(())
    }

    fn land(&mut self, py: Python<'_>, provider: Py<PyAny>) -> PyResult<Step> {
        let walk = self.walk.take().expect("a walk is under way");
        self.chain
            .get()
            .state
            .with(|state| walk.land(state, provider));
        self.phase = Phase::Done;
        self.release(py)?;
        Ok(Step::Return(
            PyBool::new(py, true).to_owned().into_any().unbind(),
        ))
    }

    fn walk(&mut self, py: Python<'_>) -> PyResult<Step> {
        let chain = self.chain.clone_ref(py);
        let chain = chain.get();
        loop {
            let walk = self.walk.as_mut().expect("a walk is under way");
            let Some(candidate) = chain.state.with(|state| walk.candidate(state)) else {
                self.phase = Phase::Done;
                self.release(py)?;
                return Ok(Step::Return(
                    PyBool::new(py, false).to_owned().into_any().unbind(),
                ));
            };
            if let Some(why) = chain.unusable(py, candidate)? {
                let walk = self.walk.as_mut().expect("a walk is under way");
                chain.state.with(|state| walk.skip(state, why));
                continue;
            }
            let rung = chain.rung(py, candidate)?;
            let provider = rung.getattr("provider")?;
            if !provider.is_none() {
                return self.land(py, provider.unbind());
            }
            let started = rung
                .getattr("factory")?
                .call0()
                .and_then(|awaitable| awaitable.call_method0("__await__"));
            let iterator = match started {
                Ok(iterator) => iterator,
                Err(error) if crate::surface::unbuilt::caught_by_except_exception(py, &error) => {
                    self.build_failed(py, error)?;
                    continue;
                }
                Err(error) => return Err(error),
            };
            self.phase = Phase::Building(iterator.unbind());
            return self.resume(py, Input::Send(py.None().into_bound(py)));
        }
    }

    fn resume(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Start => {
                if let Input::Throw(error) = input {
                    return Err(error);
                }
                let lock = self.chain.get().advance_lock.bind(py);
                let iterator = lock.call_method0("acquire")?.call_method0("__await__")?;
                self.phase = Phase::Locking(iterator.unbind());
                self.resume(py, Input::Send(py.None().into_bound(py)))
            }
            Phase::Locking(iterator) => match delegate(py, &iterator, input)? {
                Delegated::Yield(value) => {
                    self.phase = Phase::Locking(iterator);
                    Ok(Step::Yield(value))
                }
                Delegated::Return(_) => {
                    self.locked = true;
                    self.walk = Some(
                        self.chain
                            .get()
                            .state
                            .with(|state| state.begin(&self.reason)),
                    );
                    self.phase = Phase::Walking;
                    self.run_walk(py)
                }
            },
            Phase::Building(iterator) => match delegate(py, &iterator, input) {
                Ok(Delegated::Yield(value)) => {
                    self.phase = Phase::Building(iterator);
                    Ok(Step::Yield(value))
                }
                Ok(Delegated::Return(provider)) => self.land(py, provider),
                Err(error) if crate::surface::unbuilt::caught_by_except_exception(py, &error) => {
                    self.build_failed(py, error)?;
                    self.phase = Phase::Walking;
                    self.run_walk(py)
                }
                Err(error) => {
                    self.release(py)?;
                    Err(error)
                }
            },
            Phase::Walking => self.run_walk(py),
            Phase::Done => Err(pyo3::exceptions::PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            )),
        }
    }

    /// [`Self::walk`], releasing the lock when a host callable raises.
    fn run_walk(&mut self, py: Python<'_>) -> PyResult<Step> {
        match self.walk(py) {
            Ok(step) => Ok(step),
            Err(error) => {
                self.phase = Phase::Done;
                self.release(py)?;
                Err(error)
            }
        }
    }
}

impl Body for Advance {
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        self.resume(py, input)
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Start | Phase::Done => Ok(()),
            Phase::Locking(iterator) => {
                let closed = iterator.bind(py).call_method0("close");
                // `Lock.acquire` hands a released lock to its first waiter by
                // resolving the waiter's future, and wakes the next waiter
                // only when the handed-over wait ends in `CancelledError`. A
                // close (`GeneratorExit`) between the two leaves the lock
                // free with every other waiter asleep; wake the next one, as
                // a release would.
                let lock = self.chain.get().advance_lock.bind(py);
                if !lock.call_method0("locked")?.is_truthy()? && lock.hasattr("_wake_up_first")? {
                    lock.call_method0("_wake_up_first")?;
                }
                closed.map(|_| ())
            }
            Phase::Building(iterator) => {
                let closed = iterator.bind(py).call_method0("close");
                self.release(py)?;
                closed.map(|_| ())
            }
            Phase::Walking => self.release(py),
        }
    }
}

fn advance(
    instance: &Bound<'_, PyAny>,
    arguments: &Bound<'_, pyo3::types::PyDict>,
) -> PyResult<Py<PyAny>> {
    let py = instance.py();
    let reason = arguments
        .get_item("reason")?
        .ok_or_else(|| pyo3::exceptions::PyTypeError::new_err("missing argument 'reason'"))?
        .str()?
        .to_string();
    let body = Advance {
        chain: instance.cast::<PyListProviderChain>()?.clone().unbind(),
        reason,
        walk: None,
        phase: Phase::Start,
        locked: false,
    };
    Ok(NativeCoroutine::new(py, "ListProviderChain.advance", body)?.into_any())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (MODULE,))?
                .unbind(),
        ),
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let rung = py.get_type::<PyChainRung>();
    let none = || Some(py.None().into_bound(py));
    declare_dataclass(
        &rung,
        vec![
            Field {
                name: "name",
                annotation: "str",
                default: None,
            },
            Field {
                name: "model",
                annotation: "str",
                default: None,
            },
            Field {
                name: "provider",
                annotation: "ILLMProvider | None",
                default: none(),
            },
            Field {
                name: "factory",
                annotation: "ProviderFactory | None",
                default: none(),
            },
            Field {
                name: "context_window",
                annotation: "int | None",
                default: none(),
            },
            Field {
                name: "max_output_tokens",
                annotation: "int | None",
                default: none(),
            },
        ],
        true,
    )?;
    rung.setattr("__slots__", PyTuple::new(py, FIELDS)?)?;
    let chain = py.get_type::<PyListProviderChain>();
    AsyncMethod::install(
        &chain,
        "advance",
        "self, *, reason",
        Kind::Coroutine,
        advance,
    )?;
    namespace::publish(m, MODULE, "ChainRung", rung.into_any())?;
    namespace::publish(m, MODULE, "ListProviderChain", chain.into_any())?;
    crate::bind::leaves::publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
