// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.skill_index`: `SYSTEM_REMINDER_HEADER`, `_wrap`,
//! `render_skills_catalog` (a coroutine: it awaits the caller's counter on
//! the caller's loop) and `derive_skill_index_budget_tokens`.
//!
//! An entry is read the way the reference reads it, by its `name` and
//! `description` attributes; the block is the crate's
//! ([`CatalogRender`]). The counter's answer is compared with the budget by
//! Python (`count <= budget_tokens`), so a counter answering a float or an
//! int subclass is judged as the reference judges it.

use protocore::contracts::skills::SkillIndexEntry;
use protocore::runtime::skill_index::{
    CatalogRender, NonFiniteBudget, SYSTEM_REMINDER_HEADER, derive_skill_index_budget_tokens, wrap,
};
use pyo3::exceptions::{PyOverflowError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyString;

use super::awaiting::{Awaiting, Resumed};
use crate::bind::leaves::add_function;
use crate::bind::leaves::coro::{Body, Input, NativeCoroutine, Step};
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.skill_index";

/// `_wrap(lines)`.
#[pyfunction]
fn _wrap(lines: Vec<String>) -> String {
    wrap(&lines)
}

/// One entry as the render reads it (`entry.name`, `entry.description`).
fn entry_of(item: &Bound<'_, PyAny>) -> PyResult<SkillIndexEntry> {
    Ok(SkillIndexEntry {
        id: String::new(),
        name: item.getattr("name")?.extract()?,
        description: item.getattr("description")?.extract()?,
        enabled: true,
    })
}

/// Where the coroutine stands.
enum Stage {
    Start {
        render: CatalogRender,
        counter: Py<PyAny>,
    },
    Counting {
        render: CatalogRender,
        awaiting: Awaiting,
    },
    Done,
}

struct Render(Stage);

impl Render {
    fn finish(py: Python<'_>, render: CatalogRender, count: &Bound<'_, PyAny>) -> PyResult<Step> {
        let budget = render
            .budget_tokens()
            .expect("a render waiting on a count has a budget");
        let fits = count.le(budget)?;
        let block = render.settle(fits);
        Ok(Step::Return(PyString::new(py, &block).into_any().unbind()))
    }

    fn advance(
        py: Python<'_>,
        render: CatalogRender,
        awaiting: Awaiting,
        resumed: Resumed,
    ) -> PyResult<(Stage, Step)> {
        match resumed {
            Resumed::Yield(value) => Ok((Stage::Counting { render, awaiting }, Step::Yield(value))),
            Resumed::Done(count) => Ok((Stage::Done, Self::finish(py, render, count.bind(py))?)),
        }
    }
}

impl Body for Render {
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        match std::mem::replace(&mut self.0, Stage::Done) {
            Stage::Start { render, counter } => {
                if let Input::Throw(error) = input {
                    return Err(error);
                }
                let Some(text) = render.to_count() else {
                    return Ok(Step::Return(
                        PyString::new(py, &render.settle(true)).into_any().unbind(),
                    ));
                };
                let awaitable = counter.bind(py).call1((text,))?;
                let (awaiting, first) = Awaiting::start(&awaitable)?;
                let (stage, step) = Self::advance(py, render, awaiting, first)?;
                self.0 = stage;
                Ok(step)
            }
            Stage::Counting { render, awaiting } => {
                let resumed = awaiting.resume(py, input)?;
                let (stage, step) = Self::advance(py, render, awaiting, resumed)?;
                self.0 = stage;
                Ok(step)
            }
            Stage::Done => Err(pyo3::exceptions::PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            )),
        }
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        if let Stage::Counting { awaiting, .. } = std::mem::replace(&mut self.0, Stage::Done) {
            awaiting.close(py)?;
        }
        Ok(())
    }
}

/// `async def render_skills_catalog(entries, *, token_counter, budget_tokens)`.
///
/// The entries are read when the coroutine is made; nothing else runs
/// until it is awaited, as a coroutine's body does not.
#[pyfunction]
#[pyo3(signature = (entries, *, token_counter, budget_tokens))]
fn render_skills_catalog(
    py: Python<'_>,
    entries: &Bound<'_, PyAny>,
    token_counter: Py<PyAny>,
    budget_tokens: i64,
) -> PyResult<Py<NativeCoroutine>> {
    let read = entries
        .try_iter()?
        .map(|item| entry_of(&item?))
        .collect::<PyResult<Vec<_>>>()?;
    NativeCoroutine::new(
        py,
        "render_skills_catalog",
        Render(Stage::Start {
            render: CatalogRender::start(&read, budget_tokens),
            counter: token_counter,
        }),
    )
}

/// `derive_skill_index_budget_tokens(*, model_context_window, skill_index_budget_ratio)`.
#[pyfunction]
#[pyo3(name = "derive_skill_index_budget_tokens", signature = (*, model_context_window, skill_index_budget_ratio))]
fn derive_skill_index_budget_tokens_py(
    model_context_window: i64,
    skill_index_budget_ratio: f64,
) -> PyResult<i64> {
    derive_skill_index_budget_tokens(model_context_window, skill_index_budget_ratio).map_err(
        |why| match why {
            NonFiniteBudget::Nan => PyValueError::new_err(why.message()),
            NonFiniteBudget::Infinite => PyOverflowError::new_err(why.message()),
        },
    )
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add("SYSTEM_REMINDER_HEADER", SYSTEM_REMINDER_HEADER)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_wrap, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(render_skills_catalog, &ns)?)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(derive_skill_index_budget_tokens_py, &ns)?,
    )?;
    Ok(())
}
