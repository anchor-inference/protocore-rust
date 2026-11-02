// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::exceptions::PyAttributeError;
use pyo3::prelude::*;
use pyo3::types::{PyModule, PyTuple};

use protocore::contracts::llm::{ILLMProvider, LLMObservabilityContext};
use protocore::contracts::skills::SkillBundle;
use protocore::contracts::types::ToolDefinition;
use protocore::runtime::context::manager::{
    ContextBundle, ContextManager, detect_active_language, estimate_history_tokens,
};

use crate::bridge::{PyBlobStore, PyLLMProvider, RaisedError};
use crate::compat::register_submodule;
use crate::contracts::llm::observability_from_py;
use crate::contracts::runtime_constants::{snapshot_from_py, wrap_snapshot};
use crate::contracts::skills::skill_bundle_from_py;
use crate::contracts::types::{
    message_from_py, message_to_py, tool_definition_from_py, wrap_tool_definition,
};
use crate::coroutine::{self, NativeCoroutine};
use crate::runtime::context::budgets::wrap_token_budgets;
use crate::runtime::context::compaction::{
    PyCompactionState, attempt_to_py, exhausted_error, messages_from_py, report_skips, state_merge,
    state_read, write_history_back,
};

/// Output of [`PyContextManager::build_context`].
///
/// What the loop forwards to the provider: the assembled system-prompt prefix
/// and the (possibly compacted) history.
#[pyclass(
    frozen,
    subclass,
    name = "ContextBundle",
    module = "protocore.runtime.context.manager"
)]
pub(crate) struct PyContextBundle {
    inner: ContextBundle,
}

#[pymethods]
impl PyContextBundle {
    #[new]
    #[pyo3(signature = (system_prompt_sections, tools, messages, active_language, budgets))]
    fn new(
        system_prompt_sections: Vec<String>,
        tools: Bound<'_, PyAny>,
        messages: Bound<'_, PyAny>,
        active_language: String,
        budgets: Bound<'_, PyAny>,
    ) -> PyResult<Self> {
        let mut read_tools: Vec<ToolDefinition> = Vec::new();
        for item in tools.try_iter()? {
            read_tools.push(tool_definition_from_py(&item?)?);
        }
        let mut read_messages = Vec::new();
        for item in messages.try_iter()? {
            read_messages.push(message_from_py(&item?)?);
        }
        let budgets =
            crate::compat::load_value(crate::compat::py_to_value(&budgets)?).map_err(|e| {
                crate::compat::pydantic_validation_error(tools.py(), "TokenBudgets", &e)
            })?;
        Ok(Self {
            inner: ContextBundle {
                system_prompt_sections,
                tools: read_tools,
                messages: read_messages,
                active_language,
                budgets,
            },
        })
    }

    #[getter]
    fn system_prompt_sections(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(PyTuple::new(py, &self.inner.system_prompt_sections)?
            .into_any()
            .unbind())
    }

    #[getter]
    fn tools(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .inner
            .tools
            .iter()
            .map(|t| Ok(wrap_tool_definition(py, t.clone())?.into_any()))
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new(py, items)?.into_any().unbind())
    }

    #[getter]
    fn messages(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let items: Vec<Py<PyAny>> = self
            .inner
            .messages
            .iter()
            .map(|m| message_to_py(py, m.clone()))
            .collect::<PyResult<_>>()?;
        Ok(PyTuple::new(py, items)?.into_any().unbind())
    }

    #[getter]
    fn active_language(&self) -> String {
        self.inner.active_language.clone()
    }

    #[getter]
    fn budgets(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(wrap_token_budgets(py, self.inner.budgets)?.into_any())
    }

    fn __setattr__(&self, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(PyAttributeError::new_err(format!(
            "cannot assign to field '{name}'"
        )))
    }

    fn __repr__(&self) -> String {
        format!(
            "ContextBundle(active_language={:?}, messages={})",
            self.inner.active_language,
            self.inner.messages.len()
        )
    }
}

/// Return `"ru"` or `"en"` from the Cyrillic-ratio heuristic.
#[pyfunction]
#[pyo3(name = "detect_active_language")]
fn detect_active_language_py(latest_message: Option<Bound<'_, PyAny>>) -> PyResult<String> {
    let message = match latest_message {
        None => None,
        Some(obj) if obj.is_none() => None,
        Some(obj) => Some(message_from_py(&obj)?),
    };
    Ok(detect_active_language(message.as_ref()))
}

/// Sum the estimated tokens across every message in `history`.
#[pyfunction]
#[pyo3(name = "estimate_history_tokens")]
fn estimate_history_tokens_py(history: Bound<'_, PyAny>, rc: Bound<'_, PyAny>) -> PyResult<i64> {
    let history = messages_from_py(&history)?;
    let snapshot = snapshot_from_py(&rc)?;
    Ok(estimate_history_tokens(&history, &snapshot))
}

/// Builds the per-turn context bundle and drives compaction.
#[pyclass(
    dict,
    frozen,
    subclass,
    name = "ContextManager",
    module = "protocore.runtime.context.manager"
)]
pub(crate) struct PyContextManager {
    inner: Mutex<ContextManager>,
    blob_store: Py<PyAny>,
    compaction_llm: Mutex<Py<PyAny>>,
}

impl PyContextManager {
    fn snapshot(&self) -> ContextManager {
        self.inner.lock().expect("context manager").clone()
    }

    /// The provider a compaction pass summarises through.
    ///
    /// Held behind a lock rather than bound once, because a caller replaces it
    /// — a test swapping in a provider that fails is how the recovery path is
    /// exercised at all, and the reference lets it write the attribute.
    fn compaction_llm(&self) -> Py<PyAny> {
        Python::attach(|py| {
            self.compaction_llm
                .lock()
                .expect("compaction provider")
                .clone_ref(py)
        })
    }

    /// Take the collaborators a compaction pass needs.
    ///
    /// The provider is optional: a caller that hands over nothing gets Tier 1
    /// alone, which is what the reference implementation's `is not None` guard
    /// arranges.
    fn collaborators(
        &self,
        py: Python<'_>,
        shared: &coroutine::Shared,
        raised: &RaisedError,
    ) -> (PyBlobStore, Option<PyLLMProvider>) {
        let store = PyBlobStore::new(
            self.blob_store.clone_ref(py),
            shared.clone(),
            raised.clone(),
        );
        let compaction_llm = self.compaction_llm();
        let provider = if compaction_llm.bind(py).is_none() {
            None
        } else {
            Some(PyLLMProvider::new(
                compaction_llm.clone_ref(py),
                shared.clone(),
                raised.clone(),
            ))
        };
        (store, provider)
    }
}

#[pymethods]
impl PyContextManager {
    #[new]
    #[pyo3(signature = (*, rc, blob_store, compaction_llm))]
    fn new(
        rc: Bound<'_, PyAny>,
        blob_store: Py<PyAny>,
        compaction_llm: Py<PyAny>,
    ) -> PyResult<Self> {
        let snapshot = snapshot_from_py(&rc)?;
        Ok(Self {
            inner: Mutex::new(ContextManager::new(snapshot)),
            blob_store,
            compaction_llm: Mutex::new(compaction_llm),
        })
    }

    /// The provider a compaction pass summarises through.
    #[getter(_compaction_llm)]
    fn get_compaction_llm(&self, py: Python<'_>) -> Py<PyAny> {
        let _ = py;
        self.compaction_llm()
    }

    #[setter(_compaction_llm)]
    fn put_compaction_llm(&self, value: Py<PyAny>) {
        *self.compaction_llm.lock().expect("compaction provider") = value;
    }

    /// The constants this manager was built against.
    ///
    /// The reference names this one with a leading underscore and reads it
    /// from the turn loop; both spellings answer with the same snapshot.
    #[getter(_rc)]
    fn rc_private(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        self.rc(py)
    }

    #[getter]
    fn rc(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let snapshot = self.inner.lock().expect("context manager").rc().clone();
        wrap_snapshot(py, snapshot)
    }

    /// Pin a tool by name, with LRU promotion and cap enforcement.
    fn pin_tool(&self, name: &str) -> Option<String> {
        self.inner.lock().expect("context manager").pin_tool(name)
    }

    /// The current LRU-ordered pinned tool names, oldest first.
    fn pinned_tool_names(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let names = self
            .inner
            .lock()
            .expect("context manager")
            .pinned_tool_names();
        Ok(PyTuple::new(py, names)?.into_any().unbind())
    }

    /// Assemble the layered context bundle.
    #[pyo3(signature = (*, history, tools, skills_loaded=None, system_prompt_sections=None, skill_index_block=None))]
    fn build_context(
        &self,
        py: Python<'_>,
        history: Bound<'_, PyAny>,
        tools: Bound<'_, PyAny>,
        skills_loaded: Option<Bound<'_, PyAny>>,
        system_prompt_sections: Option<Bound<'_, PyAny>>,
        skill_index_block: Option<String>,
    ) -> PyResult<Py<PyContextBundle>> {
        let history = messages_from_py(&history)?;
        let mut read_tools: Vec<ToolDefinition> = Vec::new();
        for item in tools.try_iter()? {
            read_tools.push(tool_definition_from_py(&item?)?);
        }
        let mut bundles: Vec<SkillBundle> = Vec::new();
        if let Some(loaded) = skills_loaded {
            for item in loaded.try_iter()? {
                bundles.push(skill_bundle_from_py(&item?)?);
            }
        }
        let mut sections: Vec<String> = Vec::new();
        if let Some(given) = system_prompt_sections {
            for item in given.try_iter()? {
                sections.push(item?.extract::<String>()?);
            }
        }
        let bundle = self.inner.lock().expect("context manager").build_context(
            &history,
            &read_tools,
            &bundles,
            &sections,
            skill_index_block.as_deref().unwrap_or(""),
        );
        Py::new(py, PyContextBundle { inner: bundle })
    }

    /// Run Tier 1 truncation; fall through to Tier 2 if it did not free enough.
    #[pyo3(signature = (*, history, compaction_state, tenant_id, model_name, observability=None, protect_tail_from_index=None))]
    fn run_compaction(
        &self,
        py: Python<'_>,
        history: Py<PyAny>,
        compaction_state: Py<PyCompactionState>,
        tenant_id: String,
        model_name: String,
        observability: Option<Bound<'_, PyAny>>,
        protect_tail_from_index: Option<i64>,
    ) -> PyResult<Py<NativeCoroutine>> {
        self.drive_compaction(
            py,
            history,
            compaction_state,
            tenant_id,
            model_name,
            observability,
            protect_tail_from_index,
            false,
        )
    }

    /// Run BOTH tiers unconditionally, for over-window recovery.
    #[pyo3(signature = (*, history, compaction_state, tenant_id, model_name, observability=None, protect_tail_from_index=None))]
    fn force_compaction(
        &self,
        py: Python<'_>,
        history: Py<PyAny>,
        compaction_state: Py<PyCompactionState>,
        tenant_id: String,
        model_name: String,
        observability: Option<Bound<'_, PyAny>>,
        protect_tail_from_index: Option<i64>,
    ) -> PyResult<Py<NativeCoroutine>> {
        self.drive_compaction(
            py,
            history,
            compaction_state,
            tenant_id,
            model_name,
            observability,
            protect_tail_from_index,
            true,
        )
    }

    /// Best estimate of the current prompt size in tokens.
    #[pyo3(signature = (history, *, observed_prompt_tokens=0))]
    fn current_prompt_tokens(
        &self,
        history: Bound<'_, PyAny>,
        observed_prompt_tokens: i64,
    ) -> PyResult<i64> {
        let history = messages_from_py(&history)?;
        Ok(self
            .inner
            .lock()
            .expect("context manager")
            .current_prompt_tokens(&history, observed_prompt_tokens))
    }

    /// Whether the current prompt exceeds the trigger threshold.
    #[pyo3(signature = (history, *, observed_prompt_tokens=0))]
    fn needs_compaction(
        &self,
        history: Bound<'_, PyAny>,
        observed_prompt_tokens: i64,
    ) -> PyResult<bool> {
        let history = messages_from_py(&history)?;
        Ok(self
            .inner
            .lock()
            .expect("context manager")
            .needs_compaction(&history, observed_prompt_tokens))
    }

    /// Whether the current prompt exceeds the emergency cliff.
    #[pyo3(signature = (history, *, observed_prompt_tokens=0))]
    fn needs_emergency_compaction(
        &self,
        history: Bound<'_, PyAny>,
        observed_prompt_tokens: i64,
    ) -> PyResult<bool> {
        let history = messages_from_py(&history)?;
        Ok(self
            .inner
            .lock()
            .expect("context manager")
            .needs_emergency_compaction(&history, observed_prompt_tokens))
    }
}

impl PyContextManager {
    #[allow(clippy::too_many_arguments)]
    fn drive_compaction(
        &self,
        py: Python<'_>,
        history: Py<PyAny>,
        compaction_state: Py<PyCompactionState>,
        tenant_id: String,
        model_name: String,
        observability: Option<Bound<'_, PyAny>>,
        protect_tail_from_index: Option<i64>,
        forced: bool,
    ) -> PyResult<Py<NativeCoroutine>> {
        let manager = self.snapshot();
        let before = messages_from_py(history.bind(py))?;
        let observability: Option<LLMObservabilityContext> = match observability {
            None => None,
            Some(obj) if obj.is_none() => None,
            Some(obj) => Some(observability_from_py(&obj)?),
        };
        let mut pure_state = state_read(py, &compaction_state)?;
        let shared = coroutine::shared();
        let raised = RaisedError::new();
        let (store, provider) = self.collaborators(py, &shared, &raised);
        let protect = protect_tail_from_index.map(|i| i.max(0) as usize);

        let driven = async move {
            let mut working = before.clone();
            let mut skipped = Vec::new();
            let provider_ref: Option<&dyn ILLMProvider> =
                provider.as_ref().map(|p| p as &dyn ILLMProvider);
            let outcome = if forced {
                manager
                    .force_compaction(
                        &store,
                        provider_ref,
                        &mut working,
                        &mut pure_state,
                        &tenant_id,
                        &model_name,
                        observability,
                        protect,
                        |anchor_idx, reason| skipped.push((anchor_idx, reason)),
                    )
                    .await
            } else {
                manager
                    .run_compaction(
                        &store,
                        provider_ref,
                        &mut working,
                        &mut pure_state,
                        &tenant_id,
                        &model_name,
                        observability,
                        protect,
                        |anchor_idx, reason| skipped.push((anchor_idx, reason)),
                    )
                    .await
            };
            Python::attach(|py| {
                write_history_back(py, history.bind(py), &before, &working)?;
                state_merge(py, &compaction_state, &pure_state)?;
                report_skips(py, &skipped);
                match outcome {
                    Ok(attempt) => attempt_to_py(py, attempt),
                    Err(err) => Err(exhausted_error(py, &err.0)),
                }
            })
        };
        NativeCoroutine::spawn(py, shared, driven)
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "manager",
        "protocore._native.runtime.context.manager",
    )?;
    m.add_class::<PyContextBundle>()?;
    m.add_class::<PyContextManager>()?;
    m.add_function(wrap_pyfunction!(detect_active_language_py, &m)?)?;
    m.add_function(wrap_pyfunction!(estimate_history_tokens_py, &m)?)?;
    Ok(())
}
