// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.loop_strategies`: `_logger`, `_plan_max_tokens` and
//! `_normalised_deltas` (`loop_strategies.py:68`, `:921`, `:933`), as a host
//! calls them.
//!
//! `_normalised_deltas(upstream)` is an async iterator whose first
//! `__anext__` starts the reference's generator body: `upstream` is awaited
//! when it is a coroutine, its first item decides - a `ProviderDelta`
//! passes with every later delta (anything else dropped), an
//! `LLMStreamEvent` is bridged with every later event through
//! `stream_events_to_provider_deltas`, anything else is logged and ends the
//! stream - exactly the decision of the crate's `NormalisedDeltas`, made
//! here on the host's objects.

use pyo3::exceptions::PyStopAsyncIteration;
use pyo3::prelude::*;

use crate::bind::leaves::coro::{NativeCoroutine, Ready};
use crate::bind::leaves::{add_function, facade_attr};
use crate::bind::stream::driven::{Machine, Next, coroutine};
use crate::surface::namespace;
use crate::types::runtime_constants::snapshot_of;

const MODULE: &str = "protocore.runtime.loop_strategies";
const LLM: &str = "protocore.contracts.llm";

/// `_plan_max_tokens(engine, context)`.
#[pyfunction]
#[pyo3(name = "_plan_max_tokens")]
fn plan_max_tokens(engine: &Bound<'_, PyAny>, context: &Bound<'_, PyAny>) -> PyResult<i64> {
    let rc = snapshot_of(&engine.getattr("config")?.getattr("rc")?)?;
    let budgets = context.getattr("budgets")?;
    let window = if budgets.is_truthy()? {
        Some(budgets.getattr("max_context")?.extract::<i64>()?)
    } else {
        None
    };
    Ok(protocore::runtime::loop_strategies::plan_max_tokens(
        &rc, window,
    ))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Mode {
    /// Nothing read: `upstream` not resolved yet.
    Start,
    /// Resolved, the first item not read yet.
    Unread,
    Deltas,
    Events,
    Over,
}

/// Whose copy of the adapter a stream is: the two differ only in the
/// warning an item of neither kind gets and the logger it goes to.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Flavour {
    /// `loop_strategies._normalised_deltas`.
    Plan,
    /// `query._as_provider_deltas` (`query.py:13627`).
    Query,
}

impl Flavour {
    fn logger_module(self) -> &'static str {
        match self {
            Flavour::Plan => MODULE,
            Flavour::Query => "protocore.runtime.query",
        }
    }

    fn unknown_item(self) -> &'static str {
        match self {
            Flavour::Plan => "deep_strategy: unknown plan-stream item type: %s",
            Flavour::Query => "unknown LLM stream item type: %s",
        }
    }
}

/// The async iterator `_normalised_deltas(upstream)` returns.
#[pyclass(
    name = "_normalised_deltas",
    module = "protocore.runtime.loop_strategies"
)]
pub(crate) struct PyNormalisedDeltas {
    flavour: Flavour,
    upstream: Option<Py<PyAny>>,
    /// The resolved upstream's iterator.
    iterator: Option<Py<PyAny>>,
    /// `stream_events_to_provider_deltas(_chain())`, for an event stream.
    bridged: Option<Py<PyAny>>,
    mode: Mode,
}

crate::gc::gc_class!(PyNormalisedDeltas {
    traverse: [upstream, iterator, bridged],
    clear: [upstream, iterator, bridged]
});

/// The tail of an event stream after its first event: the first event,
/// then every later `LLMStreamEvent` of the upstream (`_chain`).
#[pyclass(name = "_chain", module = "protocore.runtime.loop_strategies")]
pub(crate) struct PyChain {
    first: Option<Py<PyAny>>,
    iterator: Option<Py<PyAny>>,
    done: bool,
}

crate::gc::gc_class!(PyChain {
    traverse: [first, iterator],
    clear: [first, iterator]
});

fn anext(py: Python<'_>, it: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    Ok(py
        .import("builtins")?
        .getattr("anext")?
        .call1((it,))?
        .unbind())
}

fn is_instance(value: &Bound<'_, PyAny>, name: &str) -> PyResult<bool> {
    value.is_instance(&facade_attr(value.py(), LLM, name)?)
}

struct ChainNext {
    chain: Py<PyChain>,
}

impl Machine for ChainNext {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        let chain = self.chain.bind(py);
        let mut this = chain.borrow_mut();
        if this.done {
            return Err(PyStopAsyncIteration::new_err(()));
        }
        if let Some(first) = this.first.take() {
            return Ok(Next::Return(first));
        }
        let Some(it) = this.iterator.as_ref().map(|it| it.clone_ref(py)) else {
            this.done = true;
            return Err(PyStopAsyncIteration::new_err(()));
        };
        drop(this);
        Ok(Next::Await(anext(py, it.bind(py))?))
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        match result {
            Ok(item) => {
                if is_instance(item.bind(py), "LLMStreamEvent")? {
                    return Ok(Next::Return(item));
                }
                self.start(py)
            }
            Err(error) => {
                self.chain.bind(py).borrow_mut().done = true;
                Err(error)
            }
        }
    }
}

#[pymethods]
impl PyChain {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        coroutine(py, "_chain", ChainNext { chain: slf })
    }

    fn aclose(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        slf.bind(py).borrow_mut().done = true;
        NativeCoroutine::new(
            py,
            "_chain.aclose",
            Ready::new(|py: Python<'_>| Ok(py.None())),
        )
    }
}

struct DeltaNext {
    stream: Py<PyNormalisedDeltas>,
}

impl DeltaNext {
    fn over(&self, py: Python<'_>) -> PyErr {
        self.stream.bind(py).borrow_mut().mode = Mode::Over;
        PyStopAsyncIteration::new_err(())
    }

    /// The next await of the stream in its current mode.
    fn pull(&mut self, py: Python<'_>) -> PyResult<Next> {
        let stream = self.stream.bind(py);
        let this = stream.borrow();
        match this.mode {
            Mode::Over => Err(PyStopAsyncIteration::new_err(())),
            Mode::Start => {
                let upstream = this.upstream.as_ref().map(|u| u.clone_ref(py));
                drop(this);
                let Some(upstream) = upstream else {
                    return Err(self.over(py));
                };
                let upstream = upstream.bind(py);
                let iscoroutine = py
                    .import("inspect")?
                    .getattr("iscoroutine")?
                    .call1((upstream,))?
                    .is_truthy()?;
                if iscoroutine {
                    return Ok(Next::Await(upstream.clone().unbind()));
                }
                self.resolved(py, upstream.clone())
            }
            Mode::Unread | Mode::Deltas => {
                let it = this.iterator.as_ref().map(|i| i.clone_ref(py));
                drop(this);
                match it {
                    Some(it) => Ok(Next::Await(anext(py, it.bind(py))?)),
                    None => Err(self.over(py)),
                }
            }
            Mode::Events => {
                let bridged = this.bridged.as_ref().map(|i| i.clone_ref(py));
                drop(this);
                match bridged {
                    Some(it) => Ok(Next::Await(anext(py, it.bind(py))?)),
                    None => Err(self.over(py)),
                }
            }
        }
    }

    fn resolved(&mut self, py: Python<'_>, resolved: Bound<'_, PyAny>) -> PyResult<Next> {
        let stream = self.stream.bind(py);
        // `async for item in resolved`: an object without `__aiter__` is
        // the interpreter's `TypeError` for an `async for`.
        let it = if resolved.get_type().hasattr("__aiter__")? {
            py.import("builtins")?.getattr("aiter")?.call1((&resolved,))
        } else {
            Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "'async for' requires an object with __aiter__ method, got {}",
                resolved.get_type().name()?
            )))
        };
        let it = match it {
            Ok(it) => it,
            Err(error) => {
                stream.borrow_mut().mode = Mode::Over;
                return Err(error);
            }
        };
        {
            let mut this = stream.borrow_mut();
            this.iterator = Some(it.unbind());
            this.mode = Mode::Unread;
        }
        self.pull(py)
    }
}

impl Machine for DeltaNext {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        self.pull(py)
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        let mode = self.stream.bind(py).borrow().mode;
        let item = match result {
            Ok(item) => item.into_bound(py),
            Err(error) => {
                self.stream.bind(py).borrow_mut().mode = Mode::Over;
                if error.is_instance_of::<PyStopAsyncIteration>(py) {
                    return Err(PyStopAsyncIteration::new_err(()));
                }
                return Err(error);
            }
        };
        match mode {
            Mode::Start => self.resolved(py, item),
            Mode::Unread => {
                // `if first is None: return` - a `None` first item ends the
                // stream without a word, as no item at all does.
                if item.is_none() {
                    return Err(self.over(py));
                }
                if is_instance(&item, "ProviderDelta")? {
                    self.stream.bind(py).borrow_mut().mode = Mode::Deltas;
                    return Ok(Next::Return(item.unbind()));
                }
                if is_instance(&item, "LLMStreamEvent")? {
                    let stream = self.stream.bind(py);
                    let iterator = stream.borrow_mut().iterator.take();
                    let chain = Py::new(
                        py,
                        PyChain {
                            first: Some(item.unbind()),
                            iterator,
                            done: false,
                        },
                    )?;
                    let bridged = facade_attr(
                        py,
                        "protocore.runtime.llm.delta_bridge",
                        "stream_events_to_provider_deltas",
                    )?
                    .call1((chain,))?;
                    {
                        let mut this = stream.borrow_mut();
                        this.bridged = Some(bridged.unbind());
                        this.mode = Mode::Events;
                    }
                    return self.pull(py);
                }
                let kind = item.get_type().name()?.to_string();
                let flavour = self.stream.bind(py).borrow().flavour;
                facade_attr(py, flavour.logger_module(), "_logger")?
                    .call_method1("warning", (flavour.unknown_item(), kind))?;
                Err(self.over(py))
            }
            Mode::Deltas => {
                if is_instance(&item, "ProviderDelta")? {
                    return Ok(Next::Return(item.unbind()));
                }
                self.pull(py)
            }
            Mode::Events => Ok(Next::Return(item.unbind())),
            Mode::Over => Err(PyStopAsyncIteration::new_err(())),
        }
    }
}

#[pymethods]
impl PyNormalisedDeltas {
    fn __aiter__(slf: Py<Self>) -> Py<Self> {
        slf
    }

    fn __anext__(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        coroutine(py, "_normalised_deltas", DeltaNext { stream: slf })
    }

    /// `aclose()`: the generator ends; the upstream is left as the
    /// reference's `async for` leaves it.
    fn aclose(slf: Py<Self>, py: Python<'_>) -> PyResult<Py<NativeCoroutine>> {
        slf.bind(py).borrow_mut().mode = Mode::Over;
        NativeCoroutine::new(
            py,
            "_normalised_deltas.aclose",
            Ready::new(|py: Python<'_>| Ok(py.None())),
        )
    }
}

/// `_normalised_deltas(upstream)`.
#[pyfunction]
#[pyo3(name = "_normalised_deltas")]
fn normalised_deltas(upstream: &Bound<'_, PyAny>) -> PyResult<Py<PyNormalisedDeltas>> {
    adapted_deltas(upstream, Flavour::Plan)
}

/// The adapter of `flavour` over `upstream`, before its first step.
pub(crate) fn adapted_deltas(
    upstream: &Bound<'_, PyAny>,
    flavour: Flavour,
) -> PyResult<Py<PyNormalisedDeltas>> {
    Py::new(
        upstream.py(),
        PyNormalisedDeltas {
            flavour,
            upstream: Some(upstream.clone().unbind()),
            iterator: None,
            bridged: None,
            mode: Mode::Start,
        },
    )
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

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    add_function(&ns, MODULE, wrap_pyfunction!(plan_max_tokens, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(normalised_deltas, &ns)?)?;
    crate::bind::leaves::publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
