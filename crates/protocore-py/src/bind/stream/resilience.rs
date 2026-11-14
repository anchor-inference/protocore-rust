// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.resilience` over the crate's
//! (`protocore::runtime::resilience`).
//!
//! The decisions - classification, backoff, deadline reserve, the policy,
//! what the transport loop does with a decision - are the crate's. This side
//! reads the host's objects the way the reference reads them, in its order
//! (`isinstance`, `str(exc).lower()`, `getattr(..., default)`, `float()`,
//! truthiness), draws the jitter from the caller's `random.Random` (or the
//! module `random`) so a seeded draw is the reference's, and runs the
//! coroutines (`resilient_transport_call`, the budget's methods) in the
//! awaiting task with the reference's awaits and no others
//! ([`super::driven`]).

use protocore::contracts::resilience::{
    ResilienceAction, ResilienceDecision, ResilienceErrorClass,
};
use protocore::runtime::resilience as core;
use protocore::runtime::resilience::{AfterDecision, FailureKind, FailureView, ReasonValue};
use pyo3::exceptions::{PyAttributeError, PyGeneratorExit, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyList, PyString, PyTuple};

use super::driven::{Machine, Next, coroutine};
use crate::bind::leaves::coro::NativeCoroutine;
use crate::bind::leaves::{add_function, facade_attr};
use crate::rt::host_error::is_cancelled;
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.resilience";
const CONTRACTS: &str = "protocore.contracts.resilience";

// --- reading the host's objects ---------------------------------------------------

/// `getattr(obj, name, None)`: only an `AttributeError` means "missing".
fn getattr_opt<'py>(obj: &Bound<'py, PyAny>, name: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    match obj.getattr(name) {
        Ok(value) if value.is_none() => Ok(None),
        Ok(value) => Ok(Some(value)),
        Err(error) if error.is_instance_of::<PyAttributeError>(obj.py()) => Ok(None),
        Err(error) => Err(error),
    }
}

/// `float(value)` as `_coerce_positive_seconds` reads it before the sign
/// check: `None` for `None`, a `bool`, or what `float()` refuses with a
/// `TypeError`/`ValueError`.
fn float_or_none(value: Option<&Bound<'_, PyAny>>) -> PyResult<Option<f64>> {
    let Some(value) = value else {
        return Ok(None);
    };
    if value.is_none() || value.is_instance_of::<PyBool>() {
        return Ok(None);
    }
    let py = value.py();
    match py.import("builtins")?.getattr("float")?.call1((value,)) {
        Ok(f) => Ok(Some(f.extract()?)),
        Err(error)
            if error.is_instance_of::<PyTypeError>(py)
                || error.is_instance_of::<PyValueError>(py) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

/// `getattr(reason, "value", reason)`, as a reason value.
fn reason_value(reason: &Bound<'_, PyAny>) -> PyResult<ReasonValue> {
    let value = match reason.getattr("value") {
        Ok(v) => v,
        Err(error) if error.is_instance_of::<PyAttributeError>(reason.py()) => reason.clone(),
        Err(error) => return Err(error),
    };
    if value.is_instance_of::<PyString>() {
        Ok(ReasonValue::Str(value.extract()?))
    } else {
        Ok(ReasonValue::Other)
    }
}

/// One host exception, as the crate's classifier reads it.
struct PyFailure<'a, 'py>(&'a Bound<'py, PyAny>);

impl PyFailure<'_, '_> {
    fn is(&self, module: &str, name: &str) -> PyResult<bool> {
        let class = if module == "builtins" {
            self.0.py().import("builtins")?.getattr(name)?
        } else {
            facade_attr(self.0.py(), module, name)?
        };
        self.0.is_instance(&class)
    }

    fn verdict(&self) -> PyResult<Option<Bound<'_, PyAny>>> {
        // `_classified_verdict(exc)`.
        getattr_opt(self.0, "classified")
    }
}

impl FailureView for PyFailure<'_, '_> {
    type Error = PyErr;

    fn kind(&self) -> FailureKind {
        let checks: [(&str, &str, FailureKind); 5] = [
            (
                CONTRACTS,
                "ToolTransportRetryBudgetExhausted",
                FailureKind::RetryBudgetExhausted,
            ),
            (
                CONTRACTS,
                "ToolTransportTimeout",
                FailureKind::TransportTimeout,
            ),
            (CONTRACTS, "ToolTransportError", FailureKind::TransportError),
            ("builtins", "ConnectionError", FailureKind::ConnectionError),
            ("builtins", "TimeoutError", FailureKind::TimeoutError),
        ];
        checks
            .iter()
            .find(|(m, n, _)| self.is(m, n).unwrap_or(false))
            .map_or(FailureKind::Other, |(_, _, k)| *k)
    }

    fn message_lower(&mut self) -> PyResult<String> {
        self.0.str()?.call_method0("lower")?.extract()
    }

    fn verdict_reason(&mut self) -> PyResult<Option<ReasonValue>> {
        let Some(verdict) = self.verdict()? else {
            return Ok(None);
        };
        match getattr_opt(&verdict, "reason")? {
            Some(reason) => Ok(Some(reason_value(&reason)?)),
            None => Ok(None),
        }
    }

    fn retry_after_attr(&mut self) -> PyResult<Option<f64>> {
        float_or_none(getattr_opt(self.0, "retry_after_seconds")?.as_ref())
    }

    fn verdict_retry_after_attr(&mut self) -> PyResult<Option<Option<f64>>> {
        let Some(verdict) = self.verdict()? else {
            return Ok(None);
        };
        Ok(Some(float_or_none(
            getattr_opt(&verdict, "retry_after_seconds")?.as_ref(),
        )?))
    }
}

fn error_class_py<'py>(
    py: Python<'py>,
    class: ResilienceErrorClass,
) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, CONTRACTS, "ResilienceErrorClass")?.getattr(class.as_str())
}

fn action_py<'py>(py: Python<'py>, action: ResilienceAction) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, CONTRACTS, "ResilienceAction")?.getattr(action.as_str())
}

/// An error class handed in: the enum member, or its value.
fn error_class_of(obj: &Bound<'_, PyAny>) -> PyResult<ResilienceErrorClass> {
    let value = match obj.getattr("value") {
        Ok(v) => v,
        Err(_) => obj.clone(),
    };
    let value: String = value.extract()?;
    value.parse().map_err(|e: String| PyValueError::new_err(e))
}

/// `rng.uniform(lo, hi)`, or `random.uniform` without an rng.
fn uniform_of<'py>(
    rng: Option<&Bound<'py, PyAny>>,
    py: Python<'py>,
) -> impl FnMut(f64, f64) -> PyResult<f64> + 'py {
    let rng: PyResult<Bound<'py, PyAny>> = match rng {
        Some(r) if !r.is_none() => Ok(r.clone()),
        _ => py.import("random").map(|m| m.into_any()),
    };
    move |lo, hi| {
        rng.as_ref()
            .map_err(|e| e.clone_ref(py))?
            .call_method1("uniform", (lo, hi))?
            .extract::<f64>()
    }
}

// --- module functions ------------------------------------------------------------

/// `reason_to_error_class(reason)`.
#[pyfunction]
fn reason_to_error_class<'py>(reason: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let class = core::reason_to_error_class(&reason_value(reason)?);
    error_class_py(reason.py(), class)
}

/// `_classified_verdict(exc)`.
#[pyfunction]
fn _classified_verdict<'py>(exc: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    match getattr_opt(exc, "classified")? {
        Some(v) => Ok(v),
        None => Ok(exc.py().None().into_bound(exc.py())),
    }
}

/// `_coerce_positive_seconds(value)`.
#[pyfunction]
fn _coerce_positive_seconds(value: &Bound<'_, PyAny>) -> PyResult<Option<f64>> {
    Ok(core::coerce_positive_seconds(float_or_none(Some(value))?))
}

/// `transport_retry_after_seconds(exc)`.
#[pyfunction]
fn transport_retry_after_seconds(exc: &Bound<'_, PyAny>) -> PyResult<Option<f64>> {
    core::transport_retry_after_seconds(&mut PyFailure(exc))
}

/// `classify_transport_error(exc)`.
#[pyfunction]
fn classify_transport_error<'py>(exc: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let class = core::classify_transport_error(&mut PyFailure(exc))?;
    error_class_py(exc.py(), class)
}

/// `_any_marker(haystack, markers)`.
#[pyfunction]
fn _any_marker(haystack: &Bound<'_, PyAny>, markers: &Bound<'_, PyAny>) -> PyResult<bool> {
    for marker in markers.try_iter()? {
        if haystack.contains(marker?)? {
            return Ok(true);
        }
    }
    Ok(false)
}

/// `decorrelated_jitter_backoff(*, attempt, base_seconds, max_seconds,
/// previous_delay=0.0, rng=None)`.
#[pyfunction]
#[pyo3(signature = (*, attempt, base_seconds, max_seconds, previous_delay=0.0, rng=None))]
fn decorrelated_jitter_backoff(
    py: Python<'_>,
    attempt: i64,
    base_seconds: f64,
    max_seconds: f64,
    previous_delay: f64,
    rng: Option<&Bound<'_, PyAny>>,
) -> PyResult<f64> {
    let mut uniform = uniform_of(rng, py);
    core::decorrelated_jitter_backoff(
        attempt,
        base_seconds,
        max_seconds,
        previous_delay,
        &mut uniform,
    )
}

/// `deadline_finalization_reserve_ok(*, remaining_seconds, reserve_seconds,
/// next_attempt_cost_seconds)`.
#[pyfunction]
#[pyo3(signature = (*, remaining_seconds, reserve_seconds, next_attempt_cost_seconds))]
fn deadline_finalization_reserve_ok(
    remaining_seconds: Option<f64>,
    reserve_seconds: f64,
    next_attempt_cost_seconds: f64,
) -> bool {
    core::deadline_finalization_reserve_ok(
        remaining_seconds,
        reserve_seconds,
        next_attempt_cost_seconds,
    )
}

/// `_resolve_policy_params(rc)` over a host's object: `bool(getattr(rc,
/// "resilience_enabled", False))`, `float(getattr(rc, name, 0.0) or 0.0)`.
fn params_of(rc: Option<&Bound<'_, PyAny>>) -> PyResult<core::PolicyParams> {
    let Some(rc) = rc.filter(|r| !r.is_none()) else {
        return Ok(core::PolicyParams::DISABLED);
    };
    let py = rc.py();
    let float = py.import("builtins")?.getattr("float")?;
    let read = |name: &str| -> PyResult<f64> {
        let value = match rc.getattr(name) {
            Ok(v) => v,
            Err(e) if e.is_instance_of::<PyAttributeError>(py) => return Ok(0.0),
            Err(e) => return Err(e),
        };
        if !value.is_truthy()? {
            return Ok(0.0);
        }
        float.call1((value,))?.extract()
    };
    let enabled = match rc.getattr("resilience_enabled") {
        Ok(v) => v.is_truthy()?,
        Err(e) if e.is_instance_of::<PyAttributeError>(py) => false,
        Err(e) => return Err(e),
    };
    Ok(core::PolicyParams {
        enabled,
        backoff_base_seconds: read("resilience_backoff_base_seconds")?,
        backoff_max_seconds: read("resilience_backoff_max_seconds")?,
        deadline_reserve_seconds: read("resilience_deadline_reserve_seconds")?,
    })
}

fn params_py<'py>(py: Python<'py>, p: &core::PolicyParams) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("enabled", p.enabled)?;
    kwargs.set_item("backoff_base_seconds", p.backoff_base_seconds)?;
    kwargs.set_item("backoff_max_seconds", p.backoff_max_seconds)?;
    kwargs.set_item("deadline_reserve_seconds", p.deadline_reserve_seconds)?;
    facade_attr(py, MODULE, "_PolicyParams")?.call((), Some(&kwargs))
}

/// `_resolve_policy_params(rc)`.
#[pyfunction]
fn _resolve_policy_params<'py>(
    py: Python<'py>,
    rc: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    params_py(py, &params_of(rc)?)
}

// --- ResiliencePolicy --------------------------------------------------------------

/// `ResiliencePolicy` (`resilience.py:539`).
#[pyclass(
    name = "ResiliencePolicy",
    module = "protocore.runtime.resilience",
    subclass,
    frozen
)]
pub(crate) struct PyResiliencePolicy {
    policy: core::ResiliencePolicy,
}

/// A `ResilienceDecision` of the facade from the crate's.
fn decision_py<'py>(
    py: Python<'py>,
    error_class: &Bound<'py, PyAny>,
    d: &ResilienceDecision,
) -> PyResult<Bound<'py, PyAny>> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("error_class", error_class)?;
    kwargs.set_item("action", action_py(py, d.action)?)?;
    kwargs.set_item("retryable", d.retryable)?;
    if d.backoff_seconds != 0.0 || d.backoff_seconds.is_nan() {
        kwargs.set_item("backoff_seconds", d.backoff_seconds)?;
    }
    if d.finalization_recommended {
        kwargs.set_item("finalization_recommended", true)?;
    }
    kwargs.set_item("reason_detail", d.reason_detail.as_str())?;
    facade_attr(py, CONTRACTS, "ResilienceDecision")?.call((), Some(&kwargs))
}

#[pymethods]
impl PyResiliencePolicy {
    #[new]
    #[pyo3(signature = (*, rc=None))]
    fn new(rc: Option<&Bound<'_, PyAny>>) -> PyResult<Self> {
        Ok(Self {
            policy: core::ResiliencePolicy::new(params_of(rc)?),
        })
    }

    #[getter]
    fn enabled(&self) -> bool {
        self.policy.enabled()
    }

    #[getter]
    fn _params<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        params_py(py, self.policy.params())
    }

    #[allow(
        clippy::too_many_arguments,
        reason = "the keyword arguments of the reference's decide()"
    )]
    #[pyo3(signature = (
        *,
        error_class,
        idempotent,
        attempt,
        max_attempts,
        remaining_seconds=None,
        next_call_timeout_seconds=0.0,
        previous_backoff_seconds=0.0,
        server_reset_seconds=None,
        budget_suppressed=None,
        rng=None
    ))]
    fn decide<'py>(
        &self,
        py: Python<'py>,
        error_class: &Bound<'py, PyAny>,
        idempotent: &Bound<'py, PyAny>,
        attempt: i64,
        max_attempts: i64,
        remaining_seconds: Option<f64>,
        next_call_timeout_seconds: f64,
        previous_backoff_seconds: f64,
        server_reset_seconds: Option<f64>,
        budget_suppressed: Option<&Bound<'py, PyAny>>,
        rng: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let args = core::DecideArgs {
            error_class: error_class_of(error_class)?,
            idempotent: idempotent.is_truthy()?,
            attempt,
            max_attempts,
            remaining_seconds,
            next_call_timeout_seconds,
            previous_backoff_seconds,
            server_reset_seconds,
            budget_suppressed: match budget_suppressed {
                Some(b) => b.is_truthy()?,
                None => false,
            },
        };
        let mut uniform = uniform_of(rng, py);
        let d = self.policy.decide(&args, &mut uniform)?;
        decision_py(py, error_class, &d)
    }
}

// --- TokenBucketRetryBudget -------------------------------------------------------

/// `TokenBucketRetryBudget` (`resilience.py:345`): the buckets are the
/// host's dict of `RetryBudgetState`s (injectable), mutated under the
/// host's lock.
#[pyclass(
    name = "TokenBucketRetryBudget",
    module = "protocore.runtime.resilience",
    subclass,
    frozen
)]
pub(crate) struct PyTokenBucketRetryBudget {
    max_tokens: Py<PyAny>,
    token_ratio: Py<PyAny>,
    suppress_below_ratio: Py<PyAny>,
    lock: Py<PyAny>,
    buckets: Py<PyAny>,
}

crate::gc::gc_class!(PyTokenBucketRetryBudget {
    traverse: [max_tokens, token_ratio, suppress_below_ratio, lock, buckets]
});

/// What one locked operation of the budget does.
#[derive(Clone, Copy)]
enum BucketOp {
    ConsumeOrSuppress,
    WouldSuppress,
    Charge,
    DepositSuccess,
}

impl PyTokenBucketRetryBudget {
    fn bucket<'py>(
        &self,
        py: Python<'py>,
        host_key: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let buckets = self.buckets.bind(py);
        let found = buckets.call_method1("get", (host_key,))?;
        if !found.is_none() {
            return Ok(found);
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("max_tokens", self.max_tokens.bind(py))?;
        kwargs.set_item("token_ratio", self.token_ratio.bind(py))?;
        kwargs.set_item("suppress_below_ratio", self.suppress_below_ratio.bind(py))?;
        let made = facade_attr(py, CONTRACTS, "RetryBudgetState")?.call_method(
            "full",
            (),
            Some(&kwargs),
        )?;
        buckets.set_item(host_key, &made)?;
        Ok(made)
    }

    fn apply(
        &self,
        py: Python<'_>,
        op: BucketOp,
        host_key: &Bound<'_, PyAny>,
    ) -> PyResult<Py<PyAny>> {
        let bucket = self.bucket(py, host_key)?;
        let none = py.None();
        Ok(match op {
            BucketOp::ConsumeOrSuppress => {
                if bucket.call_method0("should_suppress_retry")?.is_truthy()? {
                    PyBool::new(py, true).to_owned().into_any().unbind()
                } else {
                    bucket.call_method0("consume_retry")?;
                    PyBool::new(py, false).to_owned().into_any().unbind()
                }
            }
            BucketOp::WouldSuppress => bucket.call_method0("should_suppress_retry")?.unbind(),
            BucketOp::Charge => {
                bucket.call_method0("consume_retry")?;
                none
            }
            BucketOp::DepositSuccess => {
                bucket.call_method0("deposit_success")?;
                none
            }
        })
    }

    fn locked(
        slf: &Bound<'_, Self>,
        op: BucketOp,
        host_key: &Bound<'_, PyAny>,
        qualname: &'static str,
    ) -> PyResult<Py<NativeCoroutine>> {
        coroutine(
            slf.py(),
            qualname,
            Locked {
                budget: slf.clone().unbind(),
                op,
                host_key: host_key.clone().unbind(),
                state: LockedState::Start,
            },
        )
    }
}

enum LockedState {
    Start,
    Entering,
    Exiting(PyResult<Py<PyAny>>),
    Done,
}

/// `async with self._lock: <op>`: the lock's `__aenter__` and `__aexit__`
/// are awaited, the operation runs between them with no await.
struct Locked {
    budget: Py<PyTokenBucketRetryBudget>,
    op: BucketOp,
    host_key: Py<PyAny>,
    state: LockedState,
}

impl Locked {
    fn exit(&mut self, py: Python<'_>, body: PyResult<Py<PyAny>>) -> PyResult<Next> {
        let lock = self.budget.get().lock.bind(py).clone();
        let exit = lock.get_type().getattr("__aexit__")?;
        let awaitable = match &body {
            Ok(_) => exit.call1((&lock, py.None(), py.None(), py.None()))?,
            Err(error) => {
                let value = error.value(py);
                exit.call1((
                    &lock,
                    value.get_type(),
                    value,
                    value.getattr("__traceback__")?,
                ))?
            }
        };
        self.state = LockedState::Exiting(body);
        Ok(Next::Await(awaitable.unbind()))
    }
}

impl Machine for Locked {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        let lock = self.budget.get().lock.bind(py).clone();
        let enter = lock.get_type().getattr("__aenter__")?;
        // `async with` looks `__aexit__` up before entering.
        lock.get_type().getattr("__aexit__")?;
        self.state = LockedState::Entering;
        Ok(Next::Await(enter.call1((&lock,))?.unbind()))
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        match std::mem::replace(&mut self.state, LockedState::Done) {
            LockedState::Entering => {
                result?;
                let body = self.budget.get().apply(py, self.op, self.host_key.bind(py));
                self.exit(py, body)
            }
            LockedState::Exiting(body) => {
                let suppressed = result?;
                match body {
                    Ok(value) => Ok(Next::Return(value)),
                    Err(error) => {
                        if suppressed.bind(py).is_truthy()? {
                            Ok(Next::Return(py.None()))
                        } else {
                            Err(error)
                        }
                    }
                }
            }
            LockedState::Start | LockedState::Done => {
                result?;
                Err(pyo3::exceptions::PyRuntimeError::new_err(
                    "cannot reuse already awaited coroutine",
                ))
            }
        }
    }
}

#[pymethods]
impl PyTokenBucketRetryBudget {
    #[new]
    #[pyo3(signature = (*, max_tokens, token_ratio, suppress_below_ratio, lock=None, buckets=None))]
    fn new(
        py: Python<'_>,
        max_tokens: &Bound<'_, PyAny>,
        token_ratio: &Bound<'_, PyAny>,
        suppress_below_ratio: &Bound<'_, PyAny>,
        lock: Option<&Bound<'_, PyAny>>,
        buckets: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Self> {
        if max_tokens.le(0.0)? {
            return Err(PyValueError::new_err("max_tokens must be > 0"));
        }
        let lock = match lock.filter(|l| !l.is_none()) {
            Some(l) => l.clone().unbind(),
            None => py.import("asyncio")?.getattr("Lock")?.call0()?.unbind(),
        };
        let buckets = match buckets.filter(|b| !b.is_none()) {
            Some(b) => b.clone().unbind(),
            None => PyDict::new(py).into_any().unbind(),
        };
        Ok(Self {
            max_tokens: max_tokens.clone().unbind(),
            token_ratio: token_ratio.clone().unbind(),
            suppress_below_ratio: suppress_below_ratio.clone().unbind(),
            lock,
            buckets,
        })
    }

    #[getter]
    fn _max_tokens(&self, py: Python<'_>) -> Py<PyAny> {
        self.max_tokens.clone_ref(py)
    }

    #[getter]
    fn _token_ratio(&self, py: Python<'_>) -> Py<PyAny> {
        self.token_ratio.clone_ref(py)
    }

    #[getter]
    fn _suppress_below_ratio(&self, py: Python<'_>) -> Py<PyAny> {
        self.suppress_below_ratio.clone_ref(py)
    }

    #[getter]
    fn _lock(&self, py: Python<'_>) -> Py<PyAny> {
        self.lock.clone_ref(py)
    }

    #[getter]
    fn _buckets(&self, py: Python<'_>) -> Py<PyAny> {
        self.buckets.clone_ref(py)
    }

    fn _bucket<'py>(
        &self,
        py: Python<'py>,
        host_key: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        self.bucket(py, host_key)
    }

    fn consume_or_suppress(
        slf: &Bound<'_, Self>,
        host_key: &Bound<'_, PyAny>,
    ) -> PyResult<Py<NativeCoroutine>> {
        Self::locked(
            slf,
            BucketOp::ConsumeOrSuppress,
            host_key,
            "TokenBucketRetryBudget.consume_or_suppress",
        )
    }

    fn would_suppress(
        slf: &Bound<'_, Self>,
        host_key: &Bound<'_, PyAny>,
    ) -> PyResult<Py<NativeCoroutine>> {
        Self::locked(
            slf,
            BucketOp::WouldSuppress,
            host_key,
            "TokenBucketRetryBudget.would_suppress",
        )
    }

    fn charge(slf: &Bound<'_, Self>, host_key: &Bound<'_, PyAny>) -> PyResult<Py<NativeCoroutine>> {
        Self::locked(
            slf,
            BucketOp::Charge,
            host_key,
            "TokenBucketRetryBudget.charge",
        )
    }

    fn deposit_success(
        slf: &Bound<'_, Self>,
        host_key: &Bound<'_, PyAny>,
    ) -> PyResult<Py<NativeCoroutine>> {
        Self::locked(
            slf,
            BucketOp::DepositSuccess,
            host_key,
            "TokenBucketRetryBudget.deposit_success",
        )
    }

    /// The current bucket (a copy), or `None` for a host never seen.
    fn snapshot<'py>(
        &self,
        py: Python<'py>,
        host_key: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let bucket = self.buckets.bind(py).call_method1("get", (host_key,))?;
        if bucket.is_none() {
            return Ok(bucket);
        }
        bucket.call_method0("model_copy")
    }
}

// --- the transport loop -------------------------------------------------------------

/// Python's implicit chaining for an exception raised while `handled` is
/// being handled (the reference's `except Exception as exc:` block).
fn chained(py: Python<'_>, error: PyErr, handled: &Py<PyAny>) -> PyErr {
    let value = error.value(py);
    if !value.is(handled.bind(py))
        && value
            .getattr("__context__")
            .map(|c| c.is_none())
            .unwrap_or(false)
    {
        let _ = value.setattr("__context__", handled.bind(py));
    }
    error
}

fn warn(py: Python<'_>, message: &str, exc: &PyErr) -> PyResult<()> {
    let kwargs = PyDict::new(py);
    kwargs.set_item("exc_info", exc.value(py))?;
    py.import("logging")?
        .call_method1("getLogger", (MODULE,))?
        .call_method("warning", (message,), Some(&kwargs))?;
    Ok(())
}

/// A cancellation or `GeneratorExit` (re-raised), or another non-`Exception`
/// (never caught by `except Exception`).
fn escapes(py: Python<'_>, error: &PyErr) -> bool {
    is_cancelled(py, error)
        || error.is_instance_of::<PyGeneratorExit>(py)
        || !crate::surface::unbuilt::caught_by_except_exception(py, error)
}

/// One failed attempt being handled.
struct Handling {
    exc: Py<PyAny>,
    error_class: ResilienceErrorClass,
    consultable: bool,
}

enum TState {
    Invoking,
    Suppressing(Handling),
    Rebuilding(Handling, Py<PyAny>),
    Sleeping(Handling),
    Charging,
    Depositing(Py<PyAny>),
    Done,
}

/// `resilient_transport_call(...)` (`resilience.py:795`).
struct TransportCall {
    transport: Py<PyAny>,
    spec: Py<PyAny>,
    policy: Py<PyAny>,
    max_attempts: i64,
    budget: Option<Py<PyAny>>,
    remaining_seconds_fn: Option<Py<PyAny>>,
    on_attempt: Option<Py<PyAny>>,
    sleep: Py<PyAny>,
    rng: Option<Py<PyAny>>,
    attempt: i64,
    previous_backoff: Py<PyAny>,
    last_exc: Option<Py<PyAny>>,
    state: TState,
}

impl TransportCall {
    fn invoke(&mut self, py: Python<'_>) -> PyResult<Next> {
        self.state = TState::Invoking;
        match self
            .transport
            .bind(py)
            .call_method1("invoke", (self.spec.bind(py),))
        {
            Ok(awaitable) => Ok(Next::Await(awaitable.unbind())),
            // A raise of the call itself is inside the reference's `try`.
            Err(error) => self.failed(py, error),
        }
    }

    fn host_key<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        self.spec.bind(py).getattr("host_key")
    }

    /// `except Exception as exc:` of one attempt.
    fn failed(&mut self, py: Python<'_>, error: PyErr) -> PyResult<Next> {
        if error.is_instance(
            py,
            &facade_attr(py, CONTRACTS, "ToolTransportRetryBudgetExhausted")?,
        ) || escapes(py, &error)
        {
            return Err(error);
        }
        let exc = error.value(py).clone().into_any();
        self.last_exc = Some(exc.clone().unbind());
        let handled = exc.clone().unbind();
        let error_class = core::classify_transport_error(&mut PyFailure(&exc))
            .map_err(|e| chained(py, e, &handled))?;
        let is_last = self.attempt >= self.max_attempts;
        let idempotent = self
            .spec
            .bind(py)
            .getattr("idempotent")
            .and_then(|v| v.is_truthy())
            .map_err(|e| chained(py, e, &handled))?;
        let consultable =
            core::budget_is_consultable(self.budget.is_some(), is_last, idempotent, error_class);
        let h = Handling {
            exc: handled,
            error_class,
            consultable,
        };
        if consultable {
            let budget = self.budget.as_ref().expect("consultable").bind(py).clone();
            let awaitable = self
                .host_key(py)
                .and_then(|k| budget.call_method1("would_suppress", (k,)))
                .map_err(|e| chained(py, e, &h.exc))?;
            self.state = TState::Suppressing(h);
            return Ok(Next::Await(awaitable.unbind()));
        }
        let suppressed = PyBool::new(py, false).to_owned().into_any();
        self.decide(py, h, suppressed)
    }

    fn decide(
        &mut self,
        py: Python<'_>,
        h: Handling,
        suppressed: Bound<'_, PyAny>,
    ) -> PyResult<Next> {
        let handled = h.exc.clone_ref(py);
        self.decide_inner(py, h, suppressed)
            .map_err(|e| chained(py, e, &handled))
    }

    fn decide_inner(
        &mut self,
        py: Python<'_>,
        h: Handling,
        suppressed: Bound<'_, PyAny>,
    ) -> PyResult<Next> {
        let spec = self.spec.bind(py).clone();
        let exc = h.exc.bind(py).clone();
        let remaining = match &self.remaining_seconds_fn {
            Some(f) => f.bind(py).call0()?,
            None => py.None().into_bound(py),
        };
        let error_class = error_class_py(py, h.error_class)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("error_class", &error_class)?;
        kwargs.set_item("idempotent", spec.getattr("idempotent")?)?;
        kwargs.set_item("attempt", self.attempt)?;
        kwargs.set_item("max_attempts", self.max_attempts)?;
        kwargs.set_item("remaining_seconds", remaining)?;
        kwargs.set_item(
            "next_call_timeout_seconds",
            spec.getattr("timeout_ms")?.div(1000.0)?,
        )?;
        kwargs.set_item("previous_backoff_seconds", self.previous_backoff.bind(py))?;
        kwargs.set_item(
            "server_reset_seconds",
            core::transport_retry_after_seconds(&mut PyFailure(&exc))?,
        )?;
        kwargs.set_item("budget_suppressed", suppressed)?;
        kwargs.set_item(
            "rng",
            self.rng
                .as_ref()
                .map_or_else(|| py.None(), |r| r.clone_ref(py)),
        )?;
        let decision = self
            .policy
            .bind(py)
            .call_method("decide", (), Some(&kwargs))?;

        // The observer is best-effort telemetry (`resilience.py:904`).
        if let Some(on_attempt) = &self.on_attempt
            && let Err(error) = on_attempt
                .bind(py)
                .call1((self.attempt, &error_class, &decision))
        {
            let error = chained(py, error, &h.exc);
            if escapes(py, &error) {
                return Err(error);
            }
            warn(py, core::OBSERVER_FAILED_WARNING, &error)?;
        }

        let read = ResilienceDecision {
            error_class: h.error_class,
            action: decision
                .getattr("action")?
                .getattr("value")
                .and_then(|v| v.extract::<String>())
                .ok()
                .and_then(|v| v.parse().ok())
                .unwrap_or(ResilienceAction::BackoffAndRetry),
            retryable: decision.getattr("retryable")?.is_truthy()?,
            backoff_seconds: 0.0,
            finalization_recommended: false,
            reason_detail: String::new(),
        };
        let read = if read.retryable {
            read
        } else {
            let finalization_recommended =
                decision.getattr("finalization_recommended")?.is_truthy()?;
            let reason = decision.getattr("reason_detail")?;
            ResilienceDecision {
                finalization_recommended,
                reason_detail: if finalization_recommended && reason.is_truthy()? {
                    reason.str()?.to_string()
                } else {
                    String::new()
                },
                ..read
            }
        };
        match core::after_decision(&read) {
            AfterDecision::GiveUp { message } => {
                let kwargs = PyDict::new(py);
                kwargs.set_item("host_key", spec.getattr("host_key")?)?;
                kwargs.set_item("method_class", spec.getattr("method_class")?)?;
                let give_up = facade_attr(py, CONTRACTS, "ToolTransportRetryBudgetExhausted")?
                    .call((message,), Some(&kwargs))?;
                give_up.setattr("__cause__", &exc)?;
                give_up.setattr("__context__", &exc)?;
                Err(PyErr::from_value(give_up))
            }
            AfterDecision::Reraise => Err(PyErr::from_value(exc)),
            AfterDecision::Retry { rebuild, .. } => {
                let backoff = decision.getattr("backoff_seconds")?.unbind();
                if rebuild {
                    // `_maybe_rebuild_transport(transport)` (`resilience.py:770`).
                    let hook = getattr_opt(self.transport.bind(py), "rebuild")?;
                    if let Some(hook) = hook.filter(|h| h.is_callable()) {
                        match hook.call0() {
                            Ok(awaitable) => {
                                self.state = TState::Rebuilding(h, backoff);
                                return Ok(Next::Await(awaitable.unbind()));
                            }
                            Err(error) => {
                                let error = chained(py, error, &h.exc);
                                if escapes(py, &error) {
                                    return Err(error);
                                }
                                warn(py, core::REBUILD_FAILED_WARNING, &error)?;
                            }
                        }
                    }
                }
                self.backoff(py, h, backoff)
            }
        }
    }

    fn backoff(&mut self, py: Python<'_>, h: Handling, backoff: Py<PyAny>) -> PyResult<Next> {
        self.previous_backoff = backoff;
        let previous = self.previous_backoff.bind(py);
        if previous.gt(0.0)? {
            let awaitable = self.sleep.bind(py).call1((previous,))?;
            self.state = TState::Sleeping(h);
            return Ok(Next::Await(awaitable.unbind()));
        }
        self.charge(py, h)
    }

    fn charge(&mut self, py: Python<'_>, h: Handling) -> PyResult<Next> {
        if h.consultable {
            let budget = self.budget.as_ref().expect("consultable").bind(py).clone();
            let awaitable = budget.call_method1("charge", (self.host_key(py)?,))?;
            self.state = TState::Charging;
            return Ok(Next::Await(awaitable.unbind()));
        }
        self.next_attempt(py)
    }

    fn next_attempt(&mut self, py: Python<'_>) -> PyResult<Next> {
        self.attempt += 1;
        if self.attempt <= self.max_attempts {
            return self.invoke(py);
        }
        // The loop ran out (`resilience.py:992`).
        self.state = TState::Done;
        match self.last_exc.take() {
            Some(exc) => Err(PyErr::from_value(exc.into_bound(py))),
            None => Err(PyErr::from_value(
                facade_attr(py, CONTRACTS, "ToolTransportError")?
                    .call1((core::EXHAUSTED_WITH_NO_ERROR,))?,
            )),
        }
    }
}

impl Machine for TransportCall {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        self.attempt = 1;
        self.invoke(py)
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        match std::mem::replace(&mut self.state, TState::Done) {
            TState::Invoking => match result {
                Ok(response) => match &self.budget {
                    Some(budget) => {
                        let awaitable = budget
                            .bind(py)
                            .call_method1("deposit_success", (self.host_key(py)?,))?;
                        self.state = TState::Depositing(response);
                        Ok(Next::Await(awaitable.unbind()))
                    }
                    None => Ok(Next::Return(response)),
                },
                Err(error) => self.failed(py, error),
            },
            TState::Suppressing(h) => match result {
                Ok(suppressed) => self.decide(py, h, suppressed.into_bound(py)),
                Err(error) => Err(chained(py, error, &h.exc)),
            },
            TState::Rebuilding(h, backoff) => {
                if let Err(error) = result {
                    let error = chained(py, error, &h.exc);
                    if escapes(py, &error) {
                        return Err(error);
                    }
                    warn(py, core::REBUILD_FAILED_WARNING, &error)?;
                }
                let handled = h.exc.clone_ref(py);
                self.backoff(py, h, backoff)
                    .map_err(|e| chained(py, e, &handled))
            }
            TState::Sleeping(h) => match result {
                Ok(_) => {
                    let handled = h.exc.clone_ref(py);
                    self.charge(py, h).map_err(|e| chained(py, e, &handled))
                }
                Err(error) => Err(chained(py, error, &h.exc)),
            },
            TState::Charging => {
                if let Err(error) = result {
                    let handled = self.last_exc.as_ref().map(|e| e.clone_ref(py));
                    return Err(match handled {
                        Some(h) => chained(py, error, &h),
                        None => error,
                    });
                }
                self.next_attempt(py)
            }
            TState::Depositing(response) => {
                result?;
                Ok(Next::Return(response))
            }
            TState::Done => {
                result?;
                Err(pyo3::exceptions::PyRuntimeError::new_err(
                    "cannot reuse already awaited coroutine",
                ))
            }
        }
    }
}

/// `resilient_transport_call(transport, spec, *, policy, max_attempts, ...)`.
#[allow(
    clippy::too_many_arguments,
    reason = "the keyword arguments of the reference's resilient_transport_call()"
)]
#[pyfunction]
#[pyo3(signature = (
    transport,
    spec,
    *,
    policy,
    max_attempts,
    budget=None,
    remaining_seconds_fn=None,
    on_attempt=None,
    sleep=None,
    rng=None
))]
fn resilient_transport_call(
    py: Python<'_>,
    transport: &Bound<'_, PyAny>,
    spec: &Bound<'_, PyAny>,
    policy: &Bound<'_, PyAny>,
    max_attempts: i64,
    budget: Option<&Bound<'_, PyAny>>,
    remaining_seconds_fn: Option<&Bound<'_, PyAny>>,
    on_attempt: Option<&Bound<'_, PyAny>>,
    sleep: Option<&Bound<'_, PyAny>>,
    rng: Option<&Bound<'_, PyAny>>,
) -> PyResult<Py<NativeCoroutine>> {
    let some =
        |o: Option<&Bound<'_, PyAny>>| o.filter(|v| !v.is_none()).map(|v| v.clone().unbind());
    let sleep = match some(sleep) {
        Some(s) => s,
        None => py.import("asyncio")?.getattr("sleep")?.unbind(),
    };
    coroutine(
        py,
        "resilient_transport_call",
        TransportCall {
            transport: transport.clone().unbind(),
            spec: spec.clone().unbind(),
            policy: policy.clone().unbind(),
            max_attempts: core::effective_max_attempts(max_attempts),
            budget: some(budget),
            remaining_seconds_fn: some(remaining_seconds_fn),
            on_attempt: some(on_attempt),
            sleep,
            rng: some(rng),
            attempt: 0,
            previous_backoff: 0.0_f64.into_pyobject(py)?.into_any().unbind(),
            last_exc: None,
            state: TState::Done,
        },
    )
}

/// `_maybe_rebuild_transport(transport)` (`resilience.py:770`).
struct Rebuild {
    transport: Py<PyAny>,
}

impl Machine for Rebuild {
    fn start(&mut self, py: Python<'_>) -> PyResult<Next> {
        let hook = getattr_opt(self.transport.bind(py), "rebuild")?;
        let Some(hook) = hook.filter(|h| h.is_callable()) else {
            return Ok(Next::Return(py.None()));
        };
        match hook.call0() {
            Ok(awaitable) => Ok(Next::Await(awaitable.unbind())),
            Err(error) => self.resume(py, Err(error)),
        }
    }

    fn resume(&mut self, py: Python<'_>, result: PyResult<Py<PyAny>>) -> PyResult<Next> {
        if let Err(error) = result {
            if escapes(py, &error) {
                return Err(error);
            }
            warn(py, core::REBUILD_FAILED_WARNING, &error)?;
        }
        Ok(Next::Return(py.None()))
    }
}

#[pyfunction]
fn _maybe_rebuild_transport(
    py: Python<'_>,
    transport: &Bound<'_, PyAny>,
) -> PyResult<Py<NativeCoroutine>> {
    coroutine(
        py,
        "_maybe_rebuild_transport",
        Rebuild {
            transport: transport.clone().unbind(),
        },
    )
}

// --- registration --------------------------------------------------------------------

fn markers<'py>(py: Python<'py>, items: &[&str]) -> PyResult<Bound<'py, PyTuple>> {
    PyTuple::new(py, items)
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_LLM_REASON_TO_CLASS" => {
            let d = PyDict::new(py);
            for (reason, class) in core::LLM_REASON_TO_CLASS {
                d.set_item(*reason, error_class_py(py, *class)?)?;
            }
            Some(d.into_any().unbind())
        }
        "_RETRY_ACTION_FOR_CLASS" => {
            let d = PyDict::new(py);
            for (class, action) in core::RETRY_ACTION_FOR_CLASS {
                d.set_item(error_class_py(py, *class)?, action_py(py, *action)?)?;
            }
            Some(d.into_any().unbind())
        }
        "_PolicyParams" => {
            let fields = PyList::new(
                py,
                [
                    ("enabled", "bool"),
                    ("backoff_base_seconds", "float"),
                    ("backoff_max_seconds", "float"),
                    ("deadline_reserve_seconds", "float"),
                ],
            )?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("frozen", true)?;
            kwargs.set_item("slots", true)?;
            kwargs.set_item("module", MODULE)?;
            let class = py.import("dataclasses")?.call_method(
                "make_dataclass",
                ("_PolicyParams", fields),
                Some(&kwargs),
            )?;
            class.setattr(
                "__doc__",
                "Resolved resilience knobs (from the RC snapshot, defaults preserve).",
            )?;
            Some(class.unbind())
        }
        _ => None,
    })
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add(
        "logger",
        py.import("logging")?.call_method1("getLogger", (MODULE,))?,
    )?;
    ns.add(
        "_TRANSIENT_TIMEOUT_MARKERS",
        markers(py, core::TRANSIENT_TIMEOUT_MARKERS)?,
    )?;
    ns.add(
        "_STALE_CONNECTION_MARKERS",
        markers(py, core::STALE_CONNECTION_MARKERS)?,
    )?;
    ns.add(
        "_RATE_LIMIT_MARKERS",
        markers(py, core::RATE_LIMIT_MARKERS)?,
    )?;
    ns.add(
        "_MAX_HONOURED_RATE_LIMIT_RESET_SECONDS",
        core::MAX_HONOURED_RATE_LIMIT_RESET_SECONDS,
    )?;
    ns.add_class::<PyResiliencePolicy>()?;
    ns.add_class::<PyTokenBucketRetryBudget>()?;
    for function in [
        wrap_pyfunction!(reason_to_error_class, &ns)?,
        wrap_pyfunction!(_classified_verdict, &ns)?,
        wrap_pyfunction!(_coerce_positive_seconds, &ns)?,
        wrap_pyfunction!(transport_retry_after_seconds, &ns)?,
        wrap_pyfunction!(classify_transport_error, &ns)?,
        wrap_pyfunction!(_any_marker, &ns)?,
        wrap_pyfunction!(decorrelated_jitter_backoff, &ns)?,
        wrap_pyfunction!(deadline_finalization_reserve_ok, &ns)?,
        wrap_pyfunction!(_resolve_policy_params, &ns)?,
        wrap_pyfunction!(_maybe_rebuild_transport, &ns)?,
        wrap_pyfunction!(resilient_transport_call, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    crate::bind::leaves::publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
