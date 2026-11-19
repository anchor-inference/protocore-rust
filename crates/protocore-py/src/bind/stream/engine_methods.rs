// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The members of `QueryEngine` that belong to the stream area, over the
//! crate engine's own state.
//!
//! * attributes, as slots over `EngineState`: `last_observed_prompt_tokens`,
//!   `_token_estimate_calibration_model` and
//!   `_token_estimate_calibration_baseline` (kept across a re-arm, as the
//!   pin's `_REARM_PRESERVED_ATTRS` keeps them); `compaction_backoff_left`,
//!   `compaction_backoff_prompt_tokens`, `_exact_count_model` and
//!   `_reasoning_length_cut_count` (set afresh by a re-arm, as the pin's
//!   `rearm` takes them from a fresh constructor); and
//!   `_transient_stream_retry_count` (per turn);
//! * methods, a method block of their own on the native engine object
//!   (`multiple-pymethods`): `set_token_estimate_calibration`
//!   (`query_engine.py:4451`), `reset_recovery_state` (`:2756`),
//!   `prompt_tokens_now` (`:4485`) and `needs_compaction` (`:4601`).

use protocore::runtime::query_engine::QueryEngine;
use protocore::runtime::query_engine::state::EngineState;
use pyo3::IntoPyObjectExt;
use pyo3::prelude::*;
use pyo3::types::PyDict;

use crate::engine::core::QueryEngineCore;
use crate::engine::slot_attrs::{self, SlotAttr, SlotGet, SlotSet};

const AREA: &str = "stream";

/// A getter and a setter of one integer field of `EngineState`.
macro_rules! int_slot {
    ($get:ident, $set:ident, $field:ident, $attr:literal) => {
        fn $get(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
            engine
                .with_state_host(|s: &mut EngineState| s.$field)
                .into_py_any(py)
        }
        fn $set(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
            let value = crate::engine::slot_attrs::engine_count($attr, value)?;
            engine.with_state_host(|s: &mut EngineState| s.$field = value);
            Ok(())
        }
    };
}

int_slot!(
    get_observed,
    set_observed,
    last_observed_prompt_tokens,
    "last_observed_prompt_tokens"
);
int_slot!(
    get_backoff_left,
    set_backoff_left,
    compaction_backoff_left,
    "compaction_backoff_left"
);
int_slot!(
    get_backoff_prompt,
    set_backoff_prompt,
    compaction_backoff_prompt_tokens,
    "compaction_backoff_prompt_tokens"
);
int_slot!(
    get_cut_count,
    set_cut_count,
    reasoning_length_cut_count,
    "_reasoning_length_cut_count"
);

fn get_retry_count(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.per_turn.transient_stream_retry_count)
        .into_py_any(py)
}

fn set_retry_count(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value = crate::engine::slot_attrs::engine_count("_transient_stream_retry_count", value)?;
    engine.with_state_host(|s| s.per_turn.transient_stream_retry_count = value);
    Ok(())
}

fn get_calibration_model(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.token_estimate_calibration_model.clone())
        .into_py_any(py)
}

fn set_calibration_model(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: String = value.extract()?;
    engine.with_state_host(|s| s.token_estimate_calibration_model = value);
    Ok(())
}

fn get_calibration_baseline(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.token_estimate_calibration_baseline)
        .into_py_any(py)
}

fn set_calibration_baseline(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: f64 = value.extract()?;
    engine.with_state_host(|s| s.token_estimate_calibration_baseline = value);
    Ok(())
}

fn get_exact_count_model(engine: &QueryEngine, py: Python<'_>) -> PyResult<Py<PyAny>> {
    engine
        .with_state_host(|s| s.exact_count_model.clone())
        .into_py_any(py)
}

fn set_exact_count_model(engine: &QueryEngine, value: &Bound<'_, PyAny>) -> PyResult<()> {
    let value: Option<String> = value.extract()?;
    engine.with_state_host(|s| s.exact_count_model = value);
    Ok(())
}

#[pymethods]
impl QueryEngineCore {
    /// `set_token_estimate_calibration(factor, *, model_name)`: the config's
    /// rc with the factor (`model_copy(update=...)`, as the pin, so the
    /// constants are not validated again), the context manager's copy of it
    /// and the model it is bound to. `engine.config = ...` reaches the
    /// native config through the engine's own setter.
    #[pyo3(signature = (factor, *, model_name))]
    fn set_token_estimate_calibration(
        slf: &Bound<'_, Self>,
        factor: Bound<'_, PyAny>,
        model_name: String,
    ) -> PyResult<()> {
        let py = slf.py();
        let engine = slf.get().engine("set_token_estimate_calibration")?.clone();
        let config = slf.as_any().getattr("config")?;
        let update = PyDict::new(py);
        update.set_item("token_estimate_calibration", factor)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", update)?;
        let calibrated = config
            .getattr("rc")?
            .call_method("model_copy", (), Some(&kwargs))?;
        let fields = PyDict::new(py);
        fields.set_item("rc", &calibrated)?;
        let replaced = py
            .import("dataclasses")?
            .getattr("replace")?
            .call((config,), Some(&fields))?;
        slf.as_any().setattr("config", replaced)?;
        slf.as_any()
            .getattr("context_manager")?
            .call_method1("update_rc", (calibrated,))?;
        engine.with_state_host(|s| s.token_estimate_calibration_model = model_name);
        Ok(())
    }

    /// `engine.recovery_budget`: `self.run_state.ensure_recovery_budget(
    /// self.config.rc)` - the run state's own object, the one the turn's
    /// recoveries draw from.
    #[getter]
    fn recovery_budget<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let engine = slf.as_any();
        let rc = engine.getattr("config")?.getattr("rc")?;
        engine
            .getattr("run_state")?
            .call_method1("ensure_recovery_budget", (rc,))
    }

    /// `reset_recovery_state()`: the per-message recovery flags.
    fn reset_recovery_state(slf: &Bound<'_, Self>) -> PyResult<()> {
        slf.get()
            .engine("reset_recovery_state")?
            .with_state_host(EngineState::reset_recovery_state);
        Ok(())
    }

    /// `prompt_tokens_now()`: the provider's last count plus the estimate
    /// of what was added since, while the history it counted is still the
    /// start of the history; the calibrated estimate otherwise.
    fn prompt_tokens_now(slf: &Bound<'_, Self>) -> PyResult<i64> {
        let engine = slf.get().engine("prompt_tokens_now")?.clone();
        Ok(slf.py().detach(|| engine.prompt_tokens_now()))
    }

    /// `needs_compaction()`: `self.context_manager.needs_compaction(
    /// self.history, current_tokens=self.prompt_tokens_now())`.
    fn needs_compaction<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let engine = slf.as_any();
        let current = Self::prompt_tokens_now(slf)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("current_tokens", current)?;
        engine.getattr("context_manager")?.call_method(
            "needs_compaction",
            (engine.getattr("history")?,),
            Some(&kwargs),
        )
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    for (name, get, set) in [
        (
            "last_observed_prompt_tokens",
            get_observed as SlotGet,
            set_observed as SlotSet,
        ),
        (
            "compaction_backoff_left",
            get_backoff_left,
            set_backoff_left,
        ),
        (
            "compaction_backoff_prompt_tokens",
            get_backoff_prompt,
            set_backoff_prompt,
        ),
        (
            "_token_estimate_calibration_model",
            get_calibration_model,
            set_calibration_model,
        ),
        (
            "_token_estimate_calibration_baseline",
            get_calibration_baseline,
            set_calibration_baseline,
        ),
        (
            "_exact_count_model",
            get_exact_count_model,
            set_exact_count_model,
        ),
        ("_reasoning_length_cut_count", get_cut_count, set_cut_count),
        (
            "_transient_stream_retry_count",
            get_retry_count,
            set_retry_count,
        ),
    ] {
        slot_attrs::register(
            py,
            SlotAttr {
                name,
                area: AREA,
                get,
                set,
                del: None,
            },
        )?;
    }
    Ok(())
}
