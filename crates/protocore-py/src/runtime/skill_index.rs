// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::prelude::*;
use pyo3::types::PyModule;

use protocore::contracts::skills::SkillIndexEntry;
use protocore::runtime::skill_index::{
    self, SYSTEM_REMINDER_HEADER, derive_skill_index_budget_tokens,
};

use crate::compat::{read_model, register_submodule};
use crate::coroutine::{NativeCoroutine, await_py, shared};

/// Render the skill catalogue block for `entries`.
///
/// The counter belongs to the caller and is awaited on the caller's own event
/// loop, so the block is only measured once: the full form is built first and
/// the degraded one is reached for only when the count does not fit.
#[pyfunction]
#[pyo3(name = "render_skills_catalog")]
#[pyo3(signature = (entries, *, token_counter, budget_tokens))]
fn render_skills_catalog_py(
    py: Python<'_>,
    entries: Bound<'_, PyAny>,
    token_counter: Py<PyAny>,
    budget_tokens: i64,
) -> PyResult<Py<PyAny>> {
    let mut read: Vec<SkillIndexEntry> = Vec::new();
    for item in entries.try_iter()? {
        read.push(read_model(&item?, "SkillIndexEntry")?);
    }
    let ordered = skill_index::ordered(&read);
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        if ordered.is_empty() {
            return Python::attach(|py| Ok(pyo3::types::PyString::new(py, "").into_any().unbind()));
        }
        let full = skill_index::render_full(&ordered);
        if budget_tokens <= 0 {
            return Python::attach(|py| {
                Ok(pyo3::types::PyString::new(py, &full).into_any().unbind())
            });
        }
        let awaitable = Python::attach(|py| {
            token_counter
                .bind(py)
                .call1((full.as_str(),))
                .map(Bound::unbind)
        })?;
        let counted = await_py(&driven_shared, awaitable).await?;
        let counted: i64 = Python::attach(|py| counted.bind(py).extract())?;
        let block = if counted <= budget_tokens {
            full
        } else {
            skill_index::render_names_only(&ordered)
        };
        Python::attach(|py| Ok(pyo3::types::PyString::new(py, &block).into_any().unbind()))
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// The room the catalogue is allowed, derived from the model's window.
#[pyfunction]
#[pyo3(name = "derive_skill_index_budget_tokens")]
#[pyo3(signature = (*, model_context_window, skill_index_budget_ratio))]
fn derive_skill_index_budget_tokens_py(
    model_context_window: i64,
    skill_index_budget_ratio: f64,
) -> i64 {
    derive_skill_index_budget_tokens(model_context_window, skill_index_budget_ratio)
}

/// One block of lines inside the reminder the catalog is delivered in.
#[pyfunction]
#[pyo3(name = "_wrap")]
fn wrap_py(lines: Vec<String>) -> String {
    protocore::runtime::skill_index::wrap(&lines)
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "skill_index",
        "protocore._native.runtime.skill_index",
    )?;
    m.add("SYSTEM_REMINDER_HEADER", SYSTEM_REMINDER_HEADER)?;
    m.add_function(wrap_pyfunction!(render_skills_catalog_py, &m)?)?;
    m.add_function(wrap_pyfunction!(derive_skill_index_budget_tokens_py, &m)?)?;
    m.add_function(wrap_pyfunction!(wrap_py, &m)?)?;
    Ok(())
}
