// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.llm`: the verdict helpers (`classify_transport_exception`,
//! `provider_failure_of` and their private parts), over the facade's own
//! exceptions and `ProviderFailure`.
//!
//! The reference reads a raised exception object: its `__cause__` /
//! `__context__` chain, `OSError.errno`, and whatever `classified` carries. The
//! crate's `contracts::llm` states the same decisions over a `Raised` that has
//! no chain and no errno, so the answers here are read off the exception
//! objects, and the `ProviderFailure` they return is the native model.

use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyFrozenSet, PyInt, PyString, PyTuple};
use pyo3::wrap_pyfunction;

use crate::bind::contracts_core::support::{chain_lazy, getattr_opt};
use crate::bind::leaves::{add_function, facade_attr};

const MODULE: &str = "protocore.contracts.llm";

/// How far down a `__cause__` / `__context__` chain the classifier looks.
const CAUSE_CHAIN_DEPTH: i64 = 8;

const UNREACHABLE: [&str; 8] = [
    "ECONNREFUSED",
    "ECONNRESET",
    "ECONNABORTED",
    "EPIPE",
    "EHOSTUNREACH",
    "ENETUNREACH",
    "ENETDOWN",
    "EHOSTDOWN",
];

fn unreachable_errnos(py: Python<'_>) -> PyResult<Bound<'_, PyFrozenSet>> {
    let errno = py.import("errno")?;
    let codes = UNREACHABLE
        .iter()
        .map(|name| errno.getattr(*name))
        .collect::<PyResult<Vec<_>>>()?;
    PyFrozenSet::new(py, &codes)
}

fn failure_by_type(py: Python<'_>) -> PyResult<Bound<'_, PyDict>> {
    let reason = facade_attr(py, MODULE, "ProviderFailureReason")?;
    let table = PyDict::new(py);
    for (class, member) in [
        ("LLMRateLimitError", "rate_limit"),
        ("LLMTimeoutError", "timeout"),
        ("LLMStreamIdleError", "timeout"),
        ("LLMContextWindowExceeded", "context_overflow"),
    ] {
        table.set_item(facade_attr(py, MODULE, class)?, reason.getattr(member)?)?;
    }
    Ok(table)
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_UNREACHABLE_ERRNOS" => Some(unreachable_errnos(py)?.into_any().unbind()),
        "_FAILURE_BY_TYPE" => Some(failure_by_type(py)?.into_any().unbind()),
        _ => None,
    })
}

fn build_failure<'py>(
    py: Python<'py>,
    reason: Bound<'py, PyAny>,
    retryable: Bound<'py, PyAny>,
    should_fallback: Option<bool>,
    retry_after: Option<Bound<'py, PyAny>>,
    message: Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let class = facade_attr(py, MODULE, "ProviderFailure")?;
    let kwargs = PyDict::new(py);
    kwargs.set_item("reason", reason)?;
    kwargs.set_item("retryable", retryable)?;
    if let Some(flag) = should_fallback {
        kwargs.set_item("should_fallback", flag)?;
    }
    if let Some(seconds) = retry_after {
        kwargs.set_item("retry_after_seconds", seconds)?;
    }
    kwargs.set_item("provider_message", message)?;
    class.call((), Some(&kwargs))
}

/// The verdict for one exception of the chain, or `None`.
#[pyfunction]
fn _transport_failure<'py>(exc: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = exc.py();
    let text = exc.str()?.to_string();
    let message = if text.is_empty() {
        exc.get_type().getattr("__name__")?
    } else {
        PyString::new(py, &text).into_any()
    };
    let builtins = py.import("builtins")?;
    let reason = facade_attr(py, MODULE, "ProviderFailureReason")?;
    if exc.is_instance(&builtins.getattr("TimeoutError")?)? {
        return build_failure(
            py,
            reason.getattr("timeout")?,
            PyBool::new(py, true).to_owned().into_any(),
            None,
            None,
            message,
        )
        .map(Some);
    }
    let gaierror = py.import("socket")?.getattr("gaierror")?;
    let kinds = PyTuple::new(py, [builtins.getattr("ConnectionError")?, gaierror])?;
    let mut unreachable = exc.is_instance(&kinds)?;
    if !unreachable && exc.is_instance(&builtins.getattr("OSError")?)? {
        let errno = exc.getattr("errno")?;
        unreachable = unreachable_errnos(py)?.contains(errno)?;
    }
    if unreachable {
        return build_failure(
            py,
            reason.getattr("connection")?,
            PyBool::new(py, true).to_owned().into_any(),
            None,
            None,
            message,
        )
        .map(Some);
    }
    Ok(None)
}

/// The verdict for a failure to reach the endpoint at all, or `None`.
#[pyfunction]
fn classify_transport_exception<'py>(
    exc: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let mut seen: Vec<usize> = Vec::new();
    let mut current: Option<Bound<'py, PyAny>> = Some(exc.clone());
    for _ in 0..CAUSE_CHAIN_DEPTH {
        let Some(here) = current.clone() else {
            return Ok(None);
        };
        let id = here.as_ptr() as usize;
        if seen.contains(&id) {
            return Ok(None);
        }
        seen.push(id);
        if let Some(failure) = _transport_failure(&here)? {
            return Ok(Some(failure));
        }
        let cause = here.getattr("__cause__")?;
        let next = if cause.is_truthy()? {
            cause
        } else {
            here.getattr("__context__")?
        };
        current = if next.is_none() { None } else { Some(next) };
    }
    Ok(None)
}

/// A usable wait in seconds, or `None` for a missing or nonsensical one.
#[pyfunction]
fn _positive_seconds<'py>(value: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = value.py();
    if value.is_instance_of::<PyBool>()
        || !(value.is_instance_of::<PyInt>()
            || value.is_instance_of::<PyFloat>()
            || value.is_instance_of::<PyString>())
    {
        return Ok(None);
    }
    let seconds = match py.get_type::<PyFloat>().call1((value,)) {
        Ok(seconds) => seconds,
        Err(err) if err.is_instance_of::<PyValueError>(py) => return Ok(None),
        Err(err) => return Err(err),
    };
    let positive = seconds.gt(0.0_f64)?;
    Ok(positive.then_some(seconds))
}

/// A verdict of the adapter's own type read as a `ProviderFailure`.
#[pyfunction]
fn _lift_verdict<'py>(
    exc: &Bound<'py, PyAny>,
    verdict: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = exc.py();
    let raw_reason = match getattr_opt(verdict, "reason")? {
        Some(raw) if !raw.is_none() => raw,
        _ => return Ok(None),
    };
    let held = getattr_opt(&raw_reason, "value")?.unwrap_or_else(|| raw_reason.clone());
    let value = held.str()?;
    let reasons = facade_attr(py, MODULE, "ProviderFailureReason")?;
    let reason = match reasons.call1((&value,)) {
        Ok(member) => member,
        Err(err) if err.is_instance_of::<PyValueError>(py) => reasons.getattr("unknown")?,
        Err(err) => return Err(err),
    };
    let flag = match getattr_opt(verdict, "retryable")? {
        Some(flag) if flag.is_instance_of::<PyBool>() => flag,
        _ => {
            let own = match getattr_opt(exc, "retryable")? {
                Some(own) => own.is_truthy()?,
                None => false,
            };
            let permanent = facade_attr(py, MODULE, "PERMANENT_FAILURE_REASONS")?;
            PyBool::new(py, own && !permanent.contains(&value)?)
                .to_owned()
                .into_any()
        }
    };
    let retry_after = match getattr_opt(verdict, "retry_after_seconds")? {
        Some(seconds) => _positive_seconds(&seconds)?,
        None => None,
    };
    let should_fallback = match getattr_opt(verdict, "should_fallback")? {
        Some(flag) => flag.is_truthy()?,
        None => false,
    };
    let message = match getattr_opt(verdict, "provider_message")? {
        Some(text) if text.is_instance_of::<PyString>() => text,
        _ => PyString::new(py, "").into_any(),
    };
    build_failure(
        py,
        reason,
        flag,
        Some(should_fallback),
        retry_after,
        message,
    )
    .map(Some)
}

/// The typed verdict a raised error carries, or `None` when it has none.
#[pyfunction]
fn provider_failure_of<'py>(exc: &Bound<'py, PyAny>) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = exc.py();
    let classified = getattr_opt(exc, "classified")?.filter(|c| !c.is_none());
    let failure_class = facade_attr(py, MODULE, "ProviderFailure")?;
    if let Some(verdict) = &classified {
        if verdict.is_instance(&failure_class)? {
            return Ok(Some(verdict.clone()));
        }
        if let Some(lifted) = _lift_verdict(exc, verdict)? {
            return Ok(Some(lifted));
        }
    }
    let table = facade_attr(py, MODULE, "_FAILURE_BY_TYPE")?.cast_into::<PyDict>()?;
    for (error_type, reason) in table.iter() {
        if exc.is_instance(&error_type)? {
            let retryable = match getattr_opt(exc, "retryable")? {
                Some(own) => own.is_truthy()?,
                None => false,
            };
            return build_failure(
                py,
                reason,
                PyBool::new(py, retryable).to_owned().into_any(),
                None,
                None,
                exc.str()?.into_any(),
            )
            .map(Some);
        }
    }
    Ok(None)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add("_CAUSE_CHAIN_DEPTH", CAUSE_CHAIN_DEPTH)?;
    add_function(
        &ns,
        MODULE,
        wrap_pyfunction!(classify_transport_exception, &ns)?,
    )?;
    add_function(&ns, MODULE, wrap_pyfunction!(_transport_failure, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(provider_failure_of, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_positive_seconds, &ns)?)?;
    add_function(&ns, MODULE, wrap_pyfunction!(_lift_verdict, &ns)?)?;
    chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
