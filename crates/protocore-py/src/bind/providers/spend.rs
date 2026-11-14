// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.providers.spend` over `protocore::providers::spend`.
//!
//! `ModelPricing` is native (its arithmetic is the crate's); it keeps the
//! objects it was given, so a price reads back as the `int` or `float` it
//! was. `SpendEstimate` and `SpendSettlement` are the pin's field-only
//! dataclasses, copied by the facade; `SpendEnd`, `SpendRefused` and
//! `ISpendAdmission` are copied too. `budget_error` builds the contract's
//! `LLMProviderError` and `ProviderFailure` by their facade classes.

use protocore::providers::spend::{self as core, Count, ModelPricing, SpendRefused};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyTuple};

use super::support::{Field, declare_dataclass, frozen_error};
use crate::surface::namespace;

const MODULE: &str = "protocore.providers.spend";

/// A usage value as `_count` reads it.
fn count_of(value: Option<Bound<'_, PyAny>>) -> PyResult<Count> {
    let Some(value) = value else {
        return Ok(Count::Other);
    };
    if value.is_instance_of::<PyBool>() {
        return Ok(Count::Other);
    }
    if value.is_instance_of::<PyInt>() {
        // A count past `i128` is positive or floored to zero.
        return Ok(match value.extract::<i128>() {
            Ok(n) => Count::Int(n),
            Err(_) if value.gt(0)? => Count::Int(i128::MAX),
            Err(_) => Count::Int(0),
        });
    }
    if value.is_instance_of::<PyFloat>() {
        return Ok(Count::Float(value.extract::<f64>()?));
    }
    Ok(Count::Other)
}

/// `usage.get(key)` of any mapping.
fn usage_get<'py>(usage: &Bound<'py, PyAny>, key: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    let value = usage.call_method1("get", (key,))?;
    Ok(if value.is_none() { None } else { Some(value) })
}

/// `_count(usage, key)`: a Python `int`.
#[pyfunction]
fn _count<'py>(usage: &Bound<'py, PyAny>, key: &str) -> PyResult<Bound<'py, PyAny>> {
    let py = usage.py();
    let value = usage_get(usage, key)?;
    match value {
        Some(value) if value.is_instance_of::<PyInt>() && !value.is_instance_of::<PyBool>() => {
            let zero = 0i64.into_pyobject(py)?.into_any();
            if value.lt(&zero)? {
                Ok(zero)
            } else {
                Ok(py.get_type::<PyInt>().call1((value,))?)
            }
        }
        Some(value) if value.is_instance_of::<PyFloat>() => {
            let number = value.extract::<f64>()?;
            if !number.is_finite() || number <= 0.0 {
                return Ok(0i64.into_pyobject(py)?.into_any());
            }
            py.get_type::<PyInt>().call1((value,))
        }
        _ => Ok(0i64.into_pyobject(py)?.into_any()),
    }
}

/// A price as `__post_init__` checks it: a non-bool `int` or `float`,
/// finite and non-negative.
fn price(py: Python<'_>, field: &'static str, value: &Bound<'_, PyAny>) -> PyResult<f64> {
    let refuse = || -> PyResult<PyErr> {
        let shown = value.repr()?.to_string();
        Ok(PyValueError::new_err(
            core::PriceError { field, shown }.to_string(),
        ))
    };
    let _ = py;
    if value.is_instance_of::<PyBool>()
        || !(value.is_instance_of::<PyInt>() || value.is_instance_of::<PyFloat>())
    {
        return Err(refuse()?);
    }
    let number = match value.extract::<f64>() {
        Ok(number) => number,
        // An int too large for a float is finite, non-negative or not.
        Err(_) => {
            if value.lt(0)? {
                return Err(refuse()?);
            }
            f64::MAX
        }
    };
    if !number.is_finite() || number < 0.0 {
        return Err(refuse()?);
    }
    Ok(number)
}

/// `ModelPricing` (`spend.py:39`), a frozen dataclass with slots.
#[pyclass(module = "protocore.providers.spend", name = "ModelPricing", frozen)]
pub(crate) struct PyModelPricing {
    given: [Py<PyAny>; 5],
    pricing: ModelPricing,
}

crate::gc::gc_class!(PyModelPricing { traverse: [given] });

impl PyModelPricing {
    fn fields<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.given.iter().map(|v| v.clone_ref(py)))
    }
}

#[pymethods]
impl PyModelPricing {
    #[new]
    #[pyo3(signature = (input, output, cached_input = None, cache_write = None, reasoning = None))]
    fn new(
        py: Python<'_>,
        input: Bound<'_, PyAny>,
        output: Bound<'_, PyAny>,
        cached_input: Option<Bound<'_, PyAny>>,
        cache_write: Option<Bound<'_, PyAny>>,
        reasoning: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        let optional = |field, value: &Option<Bound<'_, PyAny>>| -> PyResult<Option<f64>> {
            match value {
                Some(value) if !value.is_none() => price(py, field, value).map(Some),
                _ => Ok(None),
            }
        };
        let pricing = ModelPricing {
            input: price(py, "input", &input)?,
            output: price(py, "output", &output)?,
            cached_input: optional("cached_input", &cached_input)?,
            cache_write: optional("cache_write", &cache_write)?,
            reasoning: optional("reasoning", &reasoning)?,
        };
        let keep = |value: Option<Bound<'_, PyAny>>| value.map_or_else(|| py.None(), Bound::unbind);
        Ok(Self {
            given: [
                input.unbind(),
                output.unbind(),
                keep(cached_input),
                keep(cache_write),
                keep(reasoning),
            ],
            pricing,
        })
    }

    #[getter]
    fn input(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[0].clone_ref(py)
    }

    #[getter]
    fn output(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[1].clone_ref(py)
    }

    #[getter]
    fn cached_input(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[2].clone_ref(py)
    }

    #[getter]
    fn cache_write(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[3].clone_ref(py)
    }

    #[getter]
    fn reasoning(&self, py: Python<'_>) -> Py<PyAny> {
        self.given[4].clone_ref(py)
    }

    #[getter]
    fn _cached_input(&self) -> f64 {
        self.pricing.cached_input_rate()
    }

    #[getter]
    fn _cache_write(&self) -> f64 {
        self.pricing.cache_write_rate()
    }

    #[getter]
    fn _reasoning(&self) -> f64 {
        self.pricing.reasoning_rate()
    }

    fn cost(&self, usage: &Bound<'_, PyAny>) -> PyResult<f64> {
        let mut counts = Vec::new();
        for key in [
            "input_tokens",
            "cache_read_tokens",
            "cache_read_input_tokens",
            "cache_creation_input_tokens",
            "output_tokens",
            "reasoning_tokens",
        ] {
            counts.push((key, count_of(usage_get(usage, key)?)?));
        }
        Ok(self.pricing.cost(|key| {
            counts
                .iter()
                .find(|(name, _)| *name == key)
                .map_or(Count::Other, |(_, count)| *count)
        }))
    }

    #[pyo3(signature = (*, prompt_tokens, max_output_tokens))]
    fn estimate(&self, prompt_tokens: f64, max_output_tokens: f64) -> f64 {
        self.pricing.estimate(prompt_tokens, max_output_tokens)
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
        for (name, value) in core::PRICE_FIELDS.iter().zip(slf.get().given.iter()) {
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

/// `budget_error(endpoint, refused)`.
#[pyfunction]
fn budget_error<'py>(
    endpoint: &Bound<'py, PyAny>,
    refused: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = endpoint.py();
    let message = refused.getattr("message")?;
    let retry = refused.getattr("retry_after_seconds")?;
    let core_refused = SpendRefused {
        message: message.str()?.to_string(),
        retry_after_seconds: if retry.is_none() {
            None
        } else {
            Some(retry.extract()?)
        },
    };
    let (text, failure) = core::budget_error(&endpoint.str()?.to_string(), &core_refused);
    let llm = py.import("protocore.contracts.llm")?;
    let reason = llm
        .getattr("ProviderFailureReason")?
        .getattr(failure.reason.as_str())?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("reason", reason)?;
    kwargs.set_item("retryable", failure.retryable)?;
    kwargs.set_item("retry_after_seconds", retry)?;
    kwargs.set_item("provider_message", message)?;
    let classified = llm.getattr("ProviderFailure")?.call((), Some(&kwargs))?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("classified", classified)?;
    llm.getattr("LLMProviderError")?
        .call((text,), Some(&kwargs))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let pricing = py.get_type::<PyModelPricing>();
    let none = || Some(py.None().into_bound(py));
    declare_dataclass(
        &pricing,
        vec![
            Field {
                name: "input",
                annotation: "float",
                default: None,
            },
            Field {
                name: "output",
                annotation: "float",
                default: None,
            },
            Field {
                name: "cached_input",
                annotation: "float | None",
                default: none(),
            },
            Field {
                name: "cache_write",
                annotation: "float | None",
                default: none(),
            },
            Field {
                name: "reasoning",
                annotation: "float | None",
                default: none(),
            },
        ],
        true,
    )?;
    pricing.setattr("__slots__", PyTuple::new(py, core::PRICE_FIELDS)?)?;
    let publish = |name: &str, value: Bound<'_, PyAny>| namespace::publish(m, MODULE, name, value);
    publish("_PER_MILLION", 1_000_000i64.into_pyobject(py)?.into_any())?;
    publish("ModelPricing", pricing.into_any())?;
    publish("_count", wrap_pyfunction!(_count, m)?.into_any())?;
    publish(
        "budget_error",
        wrap_pyfunction!(budget_error, m)?.into_any(),
    )?;
    Ok(())
}
