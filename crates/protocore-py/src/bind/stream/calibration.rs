// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `_calibrate_token_estimate(engine, request, observed, *, exact=False)`
//! (`query.py:5772`).
//!
//! The reference takes any object with the engine's shape (its tests pass a
//! dataclass with `config.rc`, `effective_model_name`, the calibration's
//! model and baseline and `set_token_estimate_calibration`). The native
//! engine's state is read off the crate engine, another object's off its
//! attributes; a new factor is written through the object's own
//! `set_token_estimate_calibration` either way, so on the native engine the
//! Python config, the crate's config and the context manager move together.
//! Every decision - the model binding, the raw estimate, the step - is the
//! crate's (`calibration_step`).

use pyo3::prelude::*;
use pyo3::types::PyDict;

use protocore::contracts::llm::LLMRequest;
use protocore::contracts::runtime_constants::SharedLoopConstants;
use protocore::runtime::query::stream::calibration_step;
use protocore::runtime::request_budget::estimate_request_prompt_tokens_uncalibrated;

use crate::compat::convert::FromHost;
use crate::engine::core::QueryEngineCore;
use crate::surface::namespace;

const QUERY: &str = "protocore.runtime.query";

fn set_calibration(engine: &Bound<'_, PyAny>, factor: f64, model: &str) -> PyResult<()> {
    let kwargs = PyDict::new(engine.py());
    kwargs.set_item("model_name", model)?;
    engine.call_method("set_token_estimate_calibration", (factor,), Some(&kwargs))?;
    Ok(())
}

#[pyfunction]
#[pyo3(signature = (engine, request, observed, *, exact = false))]
fn _calibrate_token_estimate(
    engine: &Bound<'_, PyAny>,
    request: &Bound<'_, PyAny>,
    observed: i64,
    exact: bool,
) -> PyResult<()> {
    let native_request = LLMRequest::from_host(request)?;
    let model = native_request.model.clone();
    // The native engine's state is read off the crate engine; a factor is
    // written through the engine's own `set_token_estimate_calibration`, so
    // the Python config, the crate's config and the context manager move
    // together.
    let native = match engine.cast::<QueryEngineCore>() {
        Ok(core) => Some(core.get().engine("_calibrate_token_estimate")?.clone()),
        Err(_) => None,
    };
    let effective: String = match &native {
        Some(native) => native.effective_model_name(),
        None => engine.getattr("effective_model_name")?.extract()?,
    };
    if model != effective {
        return Ok(());
    }
    let (bound, baseline): (String, f64) = match &native {
        Some(native) => native.with_state_host(|s| {
            (
                s.token_estimate_calibration_model.clone(),
                s.token_estimate_calibration_baseline,
            )
        }),
        None => (
            engine
                .getattr("_token_estimate_calibration_model")?
                .extract()?,
            engine
                .getattr("_token_estimate_calibration_baseline")?
                .extract()?,
        ),
    };
    if bound != model {
        set_calibration(engine, baseline, &model)?;
    }
    let rc = SharedLoopConstants::from_host(&engine.getattr("config")?.getattr("rc")?)?;
    if !rc.token_estimate_calibration_enabled || observed <= 0 {
        return Ok(());
    }
    let raw = estimate_request_prompt_tokens_uncalibrated(&native_request, &rc);
    if raw <= 0 {
        return Ok(());
    }
    if exact {
        engine.setattr("_exact_count_model", &model)?;
    }
    if let Some(step) = calibration_step(rc.token_estimate_calibration, observed, raw, exact) {
        set_calibration(engine, step, &model)?;
    }
    Ok(())
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, QUERY)?;
    ns.add_function(wrap_pyfunction!(_calibrate_token_estimate, &ns)?)?;
    Ok(())
}
