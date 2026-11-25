// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The engine members the turn policies and the live controls read and
//! write, as the pin's `QueryEngine` shows them.
//!
//! * `apply_live_controls(*, model_name, thinking_enabled, reasoning_effort)`
//!   (`query_engine.py:4421`), `effective_reasoning_effort` (`:4339`);
//! * `total_usage` (`:1222`): one `TokenUsage` object per engine, bound to
//!   the crate engine's counters (`PyTokenUsage::bound`): what the host
//!   changes in place (`engine.total_usage.add(...)`) is the engine's state,
//!   and what the turn counts is what the object shows. An object assigned
//!   (`engine.total_usage = usage`) becomes the bound one; the one it
//!   replaces, like the one a re-arm replaces, keeps its counts and is the
//!   engine's no more;
//! * `last_step_settings` (`:4617`), `history_snapshot()` (`:4647`),
//!   `effective_tool_policy` (`:2460`);
//! * `_pinned_tool_result_ids` (`:1535`) and `pin_tool_result` (`:4465`):
//!   the set is a live view over the crate's, so `engine._pinned_tool_result_ids
//!   .add(id)` is what the next request sees.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyTuple};
use std::sync::Arc;

use protocore::ports::DriveScope;
use protocore::ports::drive::{DriveId, NativeDrive};

use protocore::runtime::live_control::thinking_refusal;
use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::config::REASONING_EFFORTS;

use super::core::QueryEngineCore;
use super::slot_attrs::{self, SlotAttr};
use crate::bind::policies::records::PyTokenUsage;
use crate::compat::convert::{ToHost, model_to_host};

const AREA: &str = "policies";
const USAGE_OBJECT: &str = "total_usage";

/// The engine's `total_usage` object, if one was handed out, stops being
/// the engine's (a re-arm starts the counters over; the object keeps the
/// counts it had).
pub(crate) fn detach_usage(core: &QueryEngineCore, py: Python<'_>) -> PyResult<()> {
    let objects = core.objects.bind(py);
    if let Some(held) = objects.get_item(USAGE_OBJECT)? {
        if let Ok(usage) = held.cast::<PyTokenUsage>() {
            usage.borrow_mut().detach(py)?;
        }
        objects.del_item(USAGE_OBJECT)?;
    }
    Ok(())
}

#[pymethods]
impl QueryEngineCore {
    /// `apply_live_controls(*, model_name=None, thinking_enabled=None,
    /// reasoning_effort=None)`: the choice the next provider call runs at.
    #[pyo3(signature = (*, model_name=None, thinking_enabled=None, reasoning_effort=None))]
    fn apply_live_controls(
        slf: &Bound<'_, Self>,
        model_name: Option<String>,
        thinking_enabled: Option<bool>,
        reasoning_effort: Option<String>,
    ) -> PyResult<()> {
        let this = slf.get();
        let engine = this.engine("apply_live_controls")?;
        // `self.config`: the host's config object as it is now (a host may
        // change it in place), not the native copy of the last drive; the
        // run mode and the configured thinking are both read off it.
        let config = slf.as_any().getattr("config")?;
        let run_mode: String = config.getattr("run_mode")?.extract()?;
        // `self.effective_thinking_enabled` (`query_engine.py:4331`): the
        // reasoning recovery's override, the live control's, else the
        // config's.
        let next_thinking = match thinking_enabled {
            Some(thinking) => thinking,
            None => match protocore::runtime::query::recovery::reasoning_recovery(engine)
                .thinking_enabled
                .or_else(|| engine.with_state_host(|s| s.live_thinking_enabled))
            {
                Some(thinking) => thinking,
                None => config.getattr("thinking_enabled")?.is_truthy()?,
            },
        };
        if let Some(reason) = thinking_refusal(&run_mode, next_thinking) {
            return Err(PyValueError::new_err(reason));
        }
        if let Some(effort) = &reasoning_effort
            && !REASONING_EFFORTS.contains(&effort.as_str())
        {
            return Err(PyValueError::new_err("invalid_reasoning_effort"));
        }
        if let Some(model) = &model_name {
            if *model != engine.effective_model_name() {
                let baseline = engine.with_state_host(|s| s.token_estimate_calibration_baseline);
                // Through the engine's own method, so the Python config and
                // the context manager take the factor now, not when a drive
                // next ends.
                let kwargs = pyo3::types::PyDict::new(slf.py());
                kwargs.set_item("model_name", model)?;
                slf.call_method("set_token_estimate_calibration", (baseline,), Some(&kwargs))?;
            }
            engine.with_state_host(|s| s.live_model_name = Some(model.clone()));
        }
        if let Some(thinking) = thinking_enabled {
            engine.with_state_host(|s| s.live_thinking_enabled = Some(thinking));
        }
        if let Some(effort) = reasoning_effort {
            engine.with_state_host(|s| s.live_reasoning_effort = Some(effort));
        }
        Ok(())
    }

    /// `effective_reasoning_effort`: the live effort, else the classified
    /// one, else the config's.
    #[getter]
    fn effective_reasoning_effort(&self) -> PyResult<String> {
        Ok(self
            .engine("effective_reasoning_effort")?
            .effective_reasoning_effort())
    }

    /// `total_usage`: the engine's live counters.
    #[getter]
    fn total_usage(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(held) = self.held_value(py, "total_usage")? {
            return Ok(held);
        }
        let engine = self.engine("total_usage")?;
        let objects = self.objects.bind(py);
        if let Some(held) = objects.get_item(USAGE_OBJECT)? {
            return Ok(held.unbind());
        }
        let made = Py::new(py, PyTokenUsage::bound(engine.clone()))?.into_any();
        objects.set_item(USAGE_OBJECT, &made)?;
        Ok(made)
    }

    /// `engine.total_usage = usage` (a restore): `usage` becomes the
    /// engine's live counters; the object it replaces keeps its counts.
    #[setter]
    fn set_total_usage(&self, py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<()> {
        let engine = self.engine("total_usage")?;
        let Ok(usage) = value.cast::<PyTokenUsage>() else {
            return Err(crate::surface::unbuilt::UnbuiltError::new_err(format!(
                "{}.QueryEngine.total_usage = {} is not built yet: the engine's counters are \
                 a TokenUsage the native engine keeps",
                super::MODULE,
                value
                    .get_type()
                    .name()
                    .map(|n| n.to_string())
                    .unwrap_or_default()
            )));
        };
        // Another engine's live object stays that engine's: a copy of it is
        // what this engine takes, as the pin's assignment shares nothing
        // a later turn of the other engine could move.
        let usage = if usage
            .borrow()
            .engine()
            .is_some_and(|other| !other.same(engine))
        {
            let copy = value.call_method0("__reduce__")?;
            let (cls, args): (Bound<'_, PyAny>, Bound<'_, PyTuple>) = copy.extract()?;
            cls.call1(args)?.cast_into::<PyTokenUsage>()?
        } else {
            usage.clone()
        };
        detach_usage(self, py)?;
        usage.borrow_mut().attach(py, engine.clone())?;
        self.objects.bind(py).set_item(USAGE_OBJECT, &usage)?;
        Ok(())
    }

    /// `last_step_settings`: the settings the newest request was built with.
    #[getter]
    fn last_step_settings(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let engine = self.engine("last_step_settings")?;
        match engine.with_state_host(|s| s.last_step_settings.clone()) {
            Some(settings) => model_to_host(
                py,
                "protocore.contracts.step_settings.StepSettings",
                &settings,
            ),
            None => Ok(py.None()),
        }
    }

    /// `history_snapshot()`: the history as a tuple.
    fn history_snapshot<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let items: Vec<Bound<'py, PyAny>> = slf
            .getattr("history")?
            .try_iter()?
            .collect::<PyResult<_>>()?;
        PyTuple::new(py, items)
    }

    /// `effective_tool_policy`.
    #[getter]
    fn effective_tool_policy(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        let this = slf.get();
        let engine = this.engine("effective_tool_policy")?;
        // The config is read as it stands now: a host that changed a field
        // of it in place (`object.__setattr__(engine.config, ...)`) is read.
        engine.set_config(this.native_config(&slf.getattr("config")?)?);
        engine.effective_tool_policy().to_host(slf.py())
    }

    /// `prompt_text(name, /, **context)` (`:2383`): the named template of
    /// the run's prompt provider.
    #[pyo3(signature = (name, /, **context))]
    fn prompt_text(
        &self,
        py: Python<'_>,
        name: &str,
        context: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let engine = self.engine("prompt_text")?;
        let context: serde_json::Map<String, serde_json::Value> = match context {
            Some(context) => crate::types::pydantic::depythonize(context)?,
            None => serde_json::Map::new(),
        };
        // A call context without a drive: a provider of the host is called
        // on this thread.
        let (scope, _events) = NativeDrive::open();
        let scope: Arc<dyn DriveScope> = scope;
        let cx = engine.call_cx(scope, DriveId::next());
        let engine = engine.clone();
        let name = name.to_owned();
        py.detach(|| engine.prompt_text(&cx, &name, context))
            .map_err(|e| crate::rt::host_error::port_error_into_py(py, &e))
    }

    /// `trimmed_tool_result_ids` (`:2395`): the results stale trimming has
    /// cut so far.
    #[getter]
    fn trimmed_tool_result_ids(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        get_trimmed(self.engine("trimmed_tool_result_ids")?, py)
    }

    /// `pin_tool_result(tool_call_id)`.
    fn pin_tool_result(&self, tool_call_id: &str) -> PyResult<()> {
        self.engine("pin_tool_result")?
            .pin_tool_result(tool_call_id);
        Ok(())
    }
}

/// `engine._pinned_tool_result_ids`: a set over the crate's.
#[pyclass(
    module = "protocore.runtime.query_engine",
    name = "_PinnedToolResultIds"
)]
struct PinnedIds {
    engine: QueryEngine,
}

impl PinnedIds {
    fn sorted(&self) -> Vec<String> {
        let mut ids: Vec<String> = self
            .engine
            .with_state_host(|s| s.pinned_tool_result_ids.iter().cloned().collect());
        ids.sort();
        ids
    }
}

#[pymethods]
impl PinnedIds {
    fn add(&self, id: String) {
        self.engine.pin_tool_result(&id);
    }

    fn discard(&self, id: &str) {
        self.engine
            .with_state_host(|s| s.pinned_tool_result_ids.remove(id));
    }

    fn remove(&self, id: &str) -> PyResult<()> {
        if self
            .engine
            .with_state_host(|s| s.pinned_tool_result_ids.remove(id))
        {
            Ok(())
        } else {
            Err(pyo3::exceptions::PyKeyError::new_err(id.to_owned()))
        }
    }

    fn clear(&self) {
        self.engine
            .with_state_host(|s| s.pinned_tool_result_ids.clear());
    }

    fn update(&self, ids: Vec<String>) {
        for id in ids {
            self.engine.pin_tool_result(&id);
        }
    }

    fn __contains__(&self, id: &str) -> bool {
        self.engine
            .with_state_host(|s| s.pinned_tool_result_ids.contains(id))
    }

    fn __len__(&self) -> usize {
        self.engine
            .with_state_host(|s| s.pinned_tool_result_ids.len())
    }

    fn __iter__<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        PyList::new(py, self.sorted())?
            .try_iter()
            .map(Bound::into_any)
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let set = py
            .import("builtins")?
            .getattr("frozenset")?
            .call1((self.sorted(),))?;
        set.eq(other)
    }

    fn __repr__(&self) -> String {
        format!(
            "{{{}}}",
            self.sorted()
                .iter()
                .map(|i| format!("{i:?}"))
                .collect::<Vec<_>>()
                .join(", ")
        )
    }
}

fn get_pinned(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(Py::new(
        py,
        PinnedIds {
            engine: engine.clone(),
        },
    )?
    .into_any())
}

fn get_trimmed(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    Ok(
        pyo3::types::PyFrozenSet::new(py, engine.trimmed_tool_result_ids())?
            .into_any()
            .unbind(),
    )
}

fn set_trimmed(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let ids: Vec<String> = value
        .try_iter()?
        .map(|i| i?.extract::<String>())
        .collect::<PyResult<_>>()?;
    engine.with_state_host(|s| s.trimmed_tool_result_ids = ids.into_iter().collect());
    Ok(())
}

fn set_pinned(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let ids: Vec<String> = value
        .try_iter()?
        .map(|i| i?.extract::<String>())
        .collect::<PyResult<_>>()?;
    engine.with_state_host(|s| s.pinned_tool_result_ids = ids.into_iter().collect());
    Ok(())
}

pub(crate) fn register(py: Python<'_>) -> PyResult<()> {
    slot_attrs::register(
        py,
        SlotAttr {
            name: "_pinned_tool_result_ids",
            area: AREA,
            get: get_pinned,
            set: set_pinned,
            del: None,
        },
    )?;
    slot_attrs::register(
        py,
        SlotAttr {
            name: "_trimmed_tool_result_ids",
            area: AREA,
            get: get_trimmed,
            set: set_trimmed,
            del: None,
        },
    )
}
