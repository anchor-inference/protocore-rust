// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::{PyConnectionError, PyTimeoutError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyTuple};

use protocore::contracts::resilience::{
    RETRYABLE_ERROR_CLASSES, ResilienceAction, ResilienceErrorClass,
};
use protocore::runtime::resilience::{
    self as resilience, MAX_HONOURED_RATE_LIMIT_RESET_SECONDS, PolicyParams, PolicyStep,
    RATE_LIMIT_MARKERS, STALE_CONNECTION_MARKERS, TRANSIENT_TIMEOUT_MARKERS,
};

use crate::compat::register_submodule;
use crate::contracts::resilience::wrap_decision;
use crate::contracts::runtime_constants::snapshot_from_py;
use crate::coroutine::{NativeCoroutine, Settled, Shared, await_py, shared};

const CONTRACTS: &str = "protocore.contracts.resilience";

/// True when the raised error is an instance of a class the contracts publish.
fn raised_is(py: Python<'_>, err: &PyErr, class_name: &str) -> bool {
    let checked = || -> PyResult<bool> {
        let cls = py.import(CONTRACTS)?.getattr(class_name)?;
        err.value(py).is_instance(&cls)
    };
    checked().unwrap_or(false)
}

fn error_class_member(py: Python<'_>, inner: ResilienceErrorClass) -> PyResult<Py<PyAny>> {
    Ok(py
        .import(CONTRACTS)?
        .getattr("ResilienceErrorClass")?
        .getattr(inner.as_str())?
        .unbind())
}

/// Read a neutral class off whatever the caller passed: the interned member,
/// the text it serialises to, or anything that reads as either.
fn error_class_from_py(value: &Bound<'_, PyAny>) -> PyResult<ResilienceErrorClass> {
    let text: String = match value.getattr("value") {
        Ok(inner) => inner.extract().or_else(|_| value.extract())?,
        Err(_) => value.extract()?,
    };
    ResilienceErrorClass::ALL
        .into_iter()
        .find(|candidate| candidate.as_str() == text)
        .ok_or_else(|| {
            pyo3::exceptions::PyValueError::new_err(format!("unknown error class: '{text}'"))
        })
}

/// An attached classifier verdict, when the backend left one.
///
/// Read structurally so the core never imports the host's type: a backend
/// attaches its verdict as an attribute and this asks for it by name.
#[pyfunction]
#[pyo3(name = "_classified_verdict")]
fn classified_verdict(py: Python<'_>, exc: Bound<'_, PyAny>) -> Py<PyAny> {
    exc.getattr("classified")
        .map(Bound::unbind)
        .unwrap_or_else(|_| py.None())
}

fn verdict_of<'py>(exc: &Bound<'py, PyAny>) -> Option<Bound<'py, PyAny>> {
    match exc.getattr("classified") {
        Ok(value) if !value.is_none() => Some(value),
        _ => None,
    }
}

/// Coerce a candidate reset value to positive seconds, or to nothing.
///
/// A boolean is not a number here however readily it converts to one: `True`
/// arriving as a retry-after would otherwise become a one-second sleep.
#[pyfunction]
#[pyo3(name = "_coerce_positive_seconds")]
fn coerce_positive_seconds(value: Bound<'_, PyAny>) -> Option<f64> {
    if value.is_none() || value.is_instance_of::<pyo3::types::PyBool>() {
        return None;
    }
    // Converted the way the reference converts it — by the number constructor,
    // which reads text and anything that knows how to be a number — rather
    // than by asking for a float that is already one. A backend that put its
    // reset window in a header string still has a usable hint.
    let py = value.py();
    let converted = py
        .import("builtins")
        .ok()?
        .getattr("float")
        .ok()?
        .call1((value,))
        .ok()?;
    resilience::positive_seconds(converted.extract().ok()?)
}

/// Whether any of the markers appears in the text.
#[pyfunction]
#[pyo3(name = "_any_marker")]
fn any_marker_py(haystack: &str, markers: Vec<String>) -> bool {
    markers
        .iter()
        .any(|marker| haystack.contains(marker.as_str()))
}

/// Collapse a host classifier's reason onto a neutral class.
///
/// Accepts an enumeration member — its value is read — or plain text. A reason
/// that is neither reads as unknown, which is the default-safe answer.
#[pyfunction]
#[pyo3(name = "reason_to_error_class")]
fn reason_to_error_class_py(py: Python<'_>, reason: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let value = reason.getattr("value").unwrap_or(reason);
    let Ok(text) = value.extract::<String>() else {
        return error_class_member(py, ResilienceErrorClass::Unknown);
    };
    error_class_member(py, resilience::reason_to_error_class(&text))
}

/// Extract a server-stated reset or retry-after hint from a failure.
///
/// The error's own attribute wins over the verdict's when both are set: the
/// raiser is closest to the wire.
#[pyfunction]
#[pyo3(name = "transport_retry_after_seconds")]
fn transport_retry_after_seconds(exc: Bound<'_, PyAny>) -> PyResult<Option<f64>> {
    if let Ok(direct) = exc.getattr("retry_after_seconds")
        && let Some(seconds) = coerce_positive_seconds(direct)
    {
        return Ok(Some(seconds));
    }
    let Some(verdict) = verdict_of(&exc) else {
        return Ok(None);
    };
    let Ok(held) = verdict.getattr("retry_after_seconds") else {
        return Ok(None);
    };
    Ok(coerce_positive_seconds(held))
}

fn classify(py: Python<'_>, exc: &Bound<'_, PyAny>) -> PyResult<ResilienceErrorClass> {
    let contracts = py.import(CONTRACTS)?;
    let exhausted = contracts.getattr("ToolTransportRetryBudgetExhausted")?;
    if exc.is_instance(&exhausted)? {
        // Already a give-up signal. Reading it as unknown lets the policy
        // finalise rather than decide a fresh retry on top of one.
        return Ok(ResilienceErrorClass::Unknown);
    }
    let message = exc.str()?.to_string().to_lowercase();
    let timeout = contracts.getattr("ToolTransportTimeout")?;
    if exc.is_instance(&timeout)? {
        // A per-call deadline on its own is not a dead socket — but an
        // explicit reset in the message still routes to a rebuild.
        return Ok(if resilience::has_stale_connection_marker(&message) {
            ResilienceErrorClass::TimeoutRebuild
        } else {
            ResilienceErrorClass::TransientRetryable
        });
    }

    if let Some(verdict) = verdict_of(exc)
        && let Ok(reason) = verdict.getattr("reason")
        && !reason.is_none()
    {
        let value = reason.getattr("value").unwrap_or(reason);
        let text: String = value.extract().unwrap_or_default();
        return Ok(resilience::reason_to_error_class(&text));
    }

    let transport = contracts.getattr("ToolTransportError")?;
    if exc.is_instance(&transport)? {
        // A bare transport error: what the message says, or structural.
        return Ok(resilience::classify_by_message(&message)
            .unwrap_or(ResilienceErrorClass::DeterministicAbort));
    }

    // The stdlib's own structural types. A dead connection needs rebuilding
    // before anything is re-issued; a plain deadline does not.
    if exc.is_instance_of::<PyConnectionError>() {
        return Ok(ResilienceErrorClass::TimeoutRebuild);
    }
    if exc.is_instance_of::<PyTimeoutError>() {
        return Ok(ResilienceErrorClass::TransientRetryable);
    }

    Ok(resilience::classify_by_message(&message)
        .unwrap_or(ResilienceErrorClass::DeterministicAbort))
}

/// Classify a transport failure into a neutral error class.
///
/// In order: an explicit neutral subclass, an attached classifier verdict, the
/// stdlib's own structural types, then what the message says. Anything left
/// over is structural and aborts — an unrecognised failure masked as transient
/// becomes a retry storm that hides its own cause.
#[pyfunction]
#[pyo3(name = "classify_transport_error")]
fn classify_transport_error(py: Python<'_>, exc: Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    error_class_member(py, classify(py, &exc)?)
}

/// The next decorrelated-jitter delay, in seconds.
#[pyfunction]
#[pyo3(
    name = "decorrelated_jitter_backoff",
    signature = (*, attempt, base_seconds, max_seconds, previous_delay = 0.0, rng = None)
)]
fn decorrelated_jitter_backoff(
    py: Python<'_>,
    attempt: i64,
    base_seconds: f64,
    max_seconds: f64,
    previous_delay: f64,
    rng: Option<Bound<'_, PyAny>>,
) -> PyResult<f64> {
    let Some((lower, upper, ceiling)) =
        resilience::backoff_window(attempt, base_seconds, max_seconds, previous_delay)
    else {
        return Ok(0.0);
    };
    // The caller's own generator when it passed one, so a run can be made
    // repeatable; the shared one otherwise.
    let source = match rng {
        Some(value) if !value.is_none() => value,
        _ => py.import("random")?.into_any(),
    };
    let delay: f64 = source.call_method1("uniform", (lower, upper))?.extract()?;
    Ok(resilience::clamp_backoff(delay, ceiling))
}

/// Whether a retry still leaves the slice reserved for a full answer.
#[pyfunction]
#[pyo3(
    name = "deadline_finalization_reserve_ok",
    signature = (*, remaining_seconds, reserve_seconds, next_attempt_cost_seconds)
)]
fn deadline_finalization_reserve_ok(
    remaining_seconds: Option<f64>,
    reserve_seconds: f64,
    next_attempt_cost_seconds: f64,
) -> bool {
    resilience::deadline_finalization_reserve_ok(
        remaining_seconds,
        reserve_seconds,
        next_attempt_cost_seconds,
    )
}

/// The resolved knobs a policy decides with.
#[pyclass(
    frozen,
    subclass,
    name = "_PolicyParams",
    module = "protocore.runtime.resilience"
)]
#[derive(Clone)]
pub(crate) struct PyPolicyParams {
    inner: PolicyParams,
}

#[pymethods]
impl PyPolicyParams {
    #[new]
    #[pyo3(signature = (enabled, backoff_base_seconds, backoff_max_seconds, deadline_reserve_seconds))]
    fn new(
        enabled: bool,
        backoff_base_seconds: f64,
        backoff_max_seconds: f64,
        deadline_reserve_seconds: f64,
    ) -> Self {
        Self {
            inner: PolicyParams {
                enabled,
                backoff_base_seconds,
                backoff_max_seconds,
                deadline_reserve_seconds,
            },
        }
    }

    #[getter]
    fn enabled(&self) -> bool {
        self.inner.enabled
    }

    #[getter]
    fn backoff_base_seconds(&self) -> f64 {
        self.inner.backoff_base_seconds
    }

    #[getter]
    fn backoff_max_seconds(&self) -> f64 {
        self.inner.backoff_max_seconds
    }

    #[getter]
    fn deadline_reserve_seconds(&self) -> f64 {
        self.inner.deadline_reserve_seconds
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    /// The knobs written the way the interpreter writes them.
    ///
    /// Each number goes through the interpreter's own rendering rather than
    /// this language's, so a whole number of seconds reads as one.
    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let seconds =
            |value: f64| -> PyResult<String> { Ok(value.into_pyobject(py)?.repr()?.to_string()) };
        Ok(format!(
            "_PolicyParams(enabled={}, backoff_base_seconds={}, backoff_max_seconds={}, deadline_reserve_seconds={})",
            if self.inner.enabled { "True" } else { "False" },
            seconds(self.inner.backoff_base_seconds)?,
            seconds(self.inner.backoff_max_seconds)?,
            seconds(self.inner.deadline_reserve_seconds)?
        ))
    }
}

fn params_of(rc: Option<&Bound<'_, PyAny>>) -> PyResult<PolicyParams> {
    let Some(rc) = rc.filter(|value| !value.is_none()) else {
        return Ok(PolicyParams::default());
    };
    let snapshot = snapshot_from_py(rc)?;
    Ok(PolicyParams {
        enabled: snapshot.resilience_enabled,
        backoff_base_seconds: snapshot.resilience_backoff_base_seconds,
        backoff_max_seconds: snapshot.resilience_backoff_max_seconds,
        deadline_reserve_seconds: snapshot.resilience_deadline_reserve_seconds,
    })
}

/// Resolve the knobs a policy decides with; nothing configured is nothing on.
#[pyfunction]
#[pyo3(name = "_resolve_policy_params")]
fn resolve_policy_params(rc: Option<Bound<'_, PyAny>>) -> PyResult<PyPolicyParams> {
    Ok(PyPolicyParams {
        inner: params_of(rc.as_ref())?,
    })
}

/// The universal classify-then-act policy.
///
/// A pure decision maker: a classified failure, the call's idempotency stance,
/// the attempt index and the remaining wall clock go in; one decision comes
/// out. Stateless and deterministic, so it is testable without any transport.
/// The token bucket and the actual sleeping belong to the caller.
#[pyclass(
    name = "ResiliencePolicy",
    module = "protocore.runtime.resilience",
    subclass,
    dict
)]
pub(crate) struct PyResiliencePolicy {
    /// The knobs this policy decides with, as the object the reference keeps.
    ///
    /// Resolved once at construction and read on every decision, so replacing
    /// it changes what the policy decides — which is how a caller stands a
    /// policy up with knobs it did not have a constants snapshot for.
    params: Py<PyPolicyParams>,
}

impl PyResiliencePolicy {
    /// The knobs as the decision functions read them.
    fn knobs(&self) -> PolicyParams {
        self.params.get().inner
    }
}

#[pymethods]
impl PyResiliencePolicy {
    #[new]
    #[pyo3(signature = (*, rc = None))]
    fn new(py: Python<'_>, rc: Option<Bound<'_, PyAny>>) -> PyResult<Self> {
        Ok(Self {
            params: Py::new(
                py,
                PyPolicyParams {
                    inner: params_of(rc.as_ref())?,
                },
            )?,
        })
    }

    /// The resolved knobs themselves.
    #[getter]
    #[pyo3(name = "_params")]
    fn resolved(&self, py: Python<'_>) -> Py<PyPolicyParams> {
        self.params.clone_ref(py)
    }

    #[setter]
    #[pyo3(name = "_params")]
    fn set_resolved(&mut self, params: Py<PyPolicyParams>) {
        self.params = params;
    }

    #[getter]
    fn enabled(&self) -> bool {
        self.knobs().enabled
    }

    /// The classify-then-act verdict for one failed attempt.
    ///
    /// `attempt` is one-based and names the attempt that just failed.
    /// `budget_suppressed` is the token bucket's verdict for THIS decision —
    /// the caller consults the bucket and passes the answer, which is what
    /// keeps the policy free of mutable state.
    ///
    /// `server_reset_seconds` is an optional stated reset window, honoured
    /// only for a rate limit and taken verbatim there.
    ///
    /// `remaining_seconds` is the wall clock left before the run's deadline,
    /// or nothing when no budget is tracked. A tracked budget that has expired
    /// arrives as zero or less and the reserve then refuses the retry, rather
    /// than failing open into a call that cannot finish.
    #[pyo3(signature = (
        *,
        error_class,
        idempotent,
        attempt,
        max_attempts,
        remaining_seconds = None,
        next_call_timeout_seconds = 0.0,
        previous_backoff_seconds = 0.0,
        server_reset_seconds = None,
        budget_suppressed = false,
        rng = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn decide(
        &self,
        py: Python<'_>,
        error_class: Bound<'_, PyAny>,
        idempotent: bool,
        attempt: i64,
        max_attempts: i64,
        remaining_seconds: Option<f64>,
        next_call_timeout_seconds: f64,
        previous_backoff_seconds: f64,
        server_reset_seconds: Option<f64>,
        budget_suppressed: bool,
        rng: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        let error_class = error_class_from_py(&error_class)?;
        let knobs = self.knobs();
        let step = resilience::decide_before_backoff(
            &knobs,
            error_class,
            idempotent,
            attempt,
            max_attempts,
            budget_suppressed,
        );
        let PolicyStep::NeedsBackoff {
            error_class,
            retry_action,
        } = step
        else {
            let PolicyStep::Decided(verdict) = step else {
                unreachable!("a step is one or the other");
            };
            return wrap_decision(py, verdict);
        };
        // The backoff is drawn BEFORE the reserve is checked: what the next
        // attempt costs is its sleep plus the call it would then make, and
        // gating on the previous sleep — zero on the first retry — lets a
        // retry eat the finalization slice.
        let backoff = decorrelated_jitter_backoff(
            py,
            attempt,
            knobs.backoff_base_seconds,
            knobs.backoff_max_seconds,
            previous_backoff_seconds,
            rng,
        )?;
        wrap_decision(
            py,
            resilience::decide_with_backoff(
                &knobs,
                error_class,
                retry_action,
                backoff,
                server_reset_seconds,
                remaining_seconds,
                next_call_timeout_seconds,
            ),
        )
    }
}

/// An async failure-rate retry budget over one bucket per host.
///
/// The buckets live in a plain mapping and are mutated under an INJECTED lock,
/// so the authority is local to the process and there is no module-level state
/// anywhere: the caller owns both the mapping and the lock. A pod limiting its
/// own multiplication is enough — the point is not to amplify a failure, not
/// to agree globally about how much of one there is.
#[pyclass(
    name = "TokenBucketRetryBudget",
    module = "protocore.runtime.resilience",
    subclass,
    dict
)]
pub(crate) struct PyTokenBucketRetryBudget {
    #[pyo3(get, set)]
    _max_tokens: f64,
    #[pyo3(get, set)]
    _token_ratio: f64,
    #[pyo3(get, set)]
    _suppress_below_ratio: f64,
    #[pyo3(get, set)]
    _lock: Py<PyAny>,
    #[pyo3(get, set)]
    _buckets: Py<PyAny>,
}

impl PyTokenBucketRetryBudget {
    /// The bucket for a host, minting a full one the first time it is asked
    /// for. The caller holds the lock.
    fn bucket(&self, py: Python<'_>, host_key: &str) -> PyResult<Py<PyAny>> {
        let buckets = self._buckets.bind(py);
        let found = buckets.call_method1("get", (host_key, py.None()))?;
        if !found.is_none() {
            return Ok(found.unbind());
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("max_tokens", self._max_tokens)?;
        kwargs.set_item("token_ratio", self._token_ratio)?;
        kwargs.set_item("suppress_below_ratio", self._suppress_below_ratio)?;
        let fresh = py
            .import(CONTRACTS)?
            .getattr("RetryBudgetState")?
            .call_method("full", (), Some(&kwargs))?;
        buckets.set_item(host_key, &fresh)?;
        Ok(fresh.unbind())
    }

    /// Take the injected lock on the caller's own loop.
    async fn hold(shared: &Shared, lock: &Py<PyAny>) -> PyResult<()> {
        let awaitable =
            Python::attach(|py| lock.bind(py).call_method0("acquire").map(Bound::unbind))?;
        await_py(shared, awaitable).await?;
        Ok(())
    }

    fn drop_hold(py: Python<'_>, lock: &Py<PyAny>) {
        let _ = lock.bind(py).call_method0("release");
    }
}

#[pymethods]
impl PyTokenBucketRetryBudget {
    #[new]
    #[pyo3(signature = (
        *,
        max_tokens,
        token_ratio,
        suppress_below_ratio,
        lock = None,
        buckets = None,
    ))]
    fn new(
        py: Python<'_>,
        max_tokens: f64,
        token_ratio: f64,
        suppress_below_ratio: f64,
        lock: Option<Py<PyAny>>,
        buckets: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        if max_tokens <= 0.0 {
            return Err(pyo3::exceptions::PyValueError::new_err(
                "max_tokens must be > 0",
            ));
        }
        let lock = match lock {
            Some(held) if !held.bind(py).is_none() => held,
            _ => py.import("asyncio")?.getattr("Lock")?.call0()?.unbind(),
        };
        let buckets = match buckets {
            Some(held) if !held.bind(py).is_none() => held,
            _ => PyDict::new(py).into_any().unbind(),
        };
        Ok(Self {
            _max_tokens: max_tokens,
            _token_ratio: token_ratio,
            _suppress_below_ratio: suppress_below_ratio,
            _lock: lock,
            _buckets: buckets,
        })
    }

    fn _bucket(&self, py: Python<'_>, host_key: &str) -> PyResult<Py<PyAny>> {
        self.bucket(py, host_key)
    }

    /// Spend one token on a retry, or say the retry must be suppressed.
    ///
    /// Answers true when the bucket is at or below its threshold — the host is
    /// failing enough that re-issuing feeds the storm — and false after
    /// spending a token.
    ///
    /// The probe-then-charge pair below is what the transport loop uses:
    /// charging here, before the policy has decided retry against finalize,
    /// spends a token on every finalize path. This atomic form remains for a
    /// caller that genuinely issues a retry exactly when the answer is yes.
    fn consume_or_suppress(&self, py: Python<'_>, host_key: String) -> PyResult<Py<PyAny>> {
        let lock = self._lock.clone_ref(py);
        let buckets = self._buckets.clone_ref(py);
        let (max_tokens, token_ratio, suppress) = (
            self._max_tokens,
            self._token_ratio,
            self._suppress_below_ratio,
        );
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            Self::hold(&driven_shared, &lock).await?;
            let out = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let bucket =
                    bucket_for(py, &buckets, &host_key, max_tokens, token_ratio, suppress)?;
                let bound = bucket.bind(py);
                if bound.call_method0("should_suppress_retry")?.is_truthy()? {
                    return Ok(true.into_pyobject(py)?.to_owned().into_any().unbind());
                }
                bound.call_method0("consume_retry")?;
                Ok(false.into_pyobject(py)?.to_owned().into_any().unbind())
            });
            Python::attach(|py| Self::drop_hold(py, &lock));
            out
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// The suppress verdict, without spending anything.
    ///
    /// The caller threads this into the policy and charges only once the
    /// decision is a retry it is actually about to issue, so a finalize never
    /// debits the budget.
    fn would_suppress(&self, py: Python<'_>, host_key: String) -> PyResult<Py<PyAny>> {
        let lock = self._lock.clone_ref(py);
        let buckets = self._buckets.clone_ref(py);
        let (max_tokens, token_ratio, suppress) = (
            self._max_tokens,
            self._token_ratio,
            self._suppress_below_ratio,
        );
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            Self::hold(&driven_shared, &lock).await?;
            let out = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let bucket =
                    bucket_for(py, &buckets, &host_key, max_tokens, token_ratio, suppress)?;
                let verdict = bucket.bind(py).call_method0("should_suppress_retry")?;
                Ok(verdict.unbind())
            });
            Python::attach(|py| Self::drop_hold(py, &lock));
            out
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// Debit one token for a retry that is ACTUALLY being issued.
    fn charge(&self, py: Python<'_>, host_key: String) -> PyResult<Py<PyAny>> {
        self.mutate(py, host_key, "consume_retry")
    }

    /// Deposit tokens for a call that succeeded.
    fn deposit_success(&self, py: Python<'_>, host_key: String) -> PyResult<Py<PyAny>> {
        self.mutate(py, host_key, "deposit_success")
    }

    /// The current bucket, copied so a reader cannot race the loop that owns it.
    fn snapshot(&self, py: Python<'_>, host_key: &str) -> PyResult<Py<PyAny>> {
        let found = self
            ._buckets
            .bind(py)
            .call_method1("get", (host_key, py.None()))?;
        if found.is_none() {
            return Ok(py.None());
        }
        Ok(found.call_method0("model_copy")?.unbind())
    }
}

/// Mint or find one host's bucket inside a driven future.
fn bucket_for(
    py: Python<'_>,
    buckets: &Py<PyAny>,
    host_key: &str,
    max_tokens: f64,
    token_ratio: f64,
    suppress_below_ratio: f64,
) -> PyResult<Py<PyAny>> {
    let bound = buckets.bind(py);
    let found = bound.call_method1("get", (host_key, py.None()))?;
    if !found.is_none() {
        return Ok(found.unbind());
    }
    let kwargs = PyDict::new(py);
    kwargs.set_item("max_tokens", max_tokens)?;
    kwargs.set_item("token_ratio", token_ratio)?;
    kwargs.set_item("suppress_below_ratio", suppress_below_ratio)?;
    let fresh = py
        .import(CONTRACTS)?
        .getattr("RetryBudgetState")?
        .call_method("full", (), Some(&kwargs))?;
    bound.set_item(host_key, &fresh)?;
    Ok(fresh.unbind())
}

impl PyTokenBucketRetryBudget {
    fn mutate(
        &self,
        py: Python<'_>,
        host_key: String,
        method: &'static str,
    ) -> PyResult<Py<PyAny>> {
        let lock = self._lock.clone_ref(py);
        let buckets = self._buckets.clone_ref(py);
        let (max_tokens, token_ratio, suppress) = (
            self._max_tokens,
            self._token_ratio,
            self._suppress_below_ratio,
        );
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            Self::hold(&driven_shared, &lock).await?;
            let out = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let bucket =
                    bucket_for(py, &buckets, &host_key, max_tokens, token_ratio, suppress)?;
                bucket.bind(py).call_method0(method)?;
                Ok(py.None())
            });
            Python::attach(|py| Self::drop_hold(py, &lock));
            out
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }
}

/// Say on the module's own logger that something best-effort went wrong.
fn warn(py: Python<'_>, message: &str) {
    let logged = || -> PyResult<()> {
        let logger = py
            .import("logging")?
            .getattr("getLogger")?
            .call1(("protocore.runtime.resilience",))?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("exc_info", true)?;
        logger.call_method("warning", (message,), Some(&kwargs))?;
        Ok(())
    };
    let _ = logged();
}

fn is_cancellation(py: Python<'_>, err: &PyErr) -> bool {
    let checked = || -> PyResult<bool> {
        let cancelled = py.import("asyncio")?.getattr("CancelledError")?;
        let generator_exit = py.import("builtins")?.getattr("GeneratorExit")?;
        Ok(err.value(py).is_instance(&cancelled)? || err.value(py).is_instance(&generator_exit)?)
    };
    checked().unwrap_or(false)
}

fn is_exception(py: Python<'_>, err: &PyErr) -> bool {
    let checked = || -> PyResult<bool> {
        let exception = py.import("builtins")?.getattr("Exception")?;
        err.value(py).is_instance(&exception)
    };
    checked().unwrap_or(false)
}

/// Invoke the transport's optional rebuild hook before a retry.
///
/// A transport without one is a graceful no-op. Cancellation propagates —
/// teardown must not be swallowed — and any other rebuild failure is
/// best-effort: the retry still proceeds on the existing transport rather than
/// the whole call failing on a hiccup in the hook.
async fn maybe_rebuild_transport(shared: &Shared, transport: &Py<PyAny>) -> PyResult<()> {
    let hook = Python::attach(|py| -> Option<Py<PyAny>> {
        let bound = transport.bind(py);
        match bound.getattr("rebuild") {
            Ok(hook) if !hook.is_none() && hook.is_callable() => Some(hook.unbind()),
            _ => None,
        }
    });
    let Some(hook) = hook else {
        return Ok(());
    };
    let called = Python::attach(|py| hook.bind(py).call0().map(Bound::unbind));
    let awaitable = match called {
        Ok(awaitable) => awaitable,
        Err(err) => {
            if Python::attach(|py| is_cancellation(py, &err)) {
                return Err(err);
            }
            Python::attach(|py| {
                warn(
                    py,
                    "resilient_transport_call transport.rebuild() raised; retrying on \
the existing transport (rebuild is best-effort)",
                )
            });
            return Ok(());
        }
    };
    match await_py(shared, awaitable).await {
        Ok(_) => Ok(()),
        Err(err) => {
            if Python::attach(|py| is_cancellation(py, &err)) {
                return Err(err);
            }
            Python::attach(|py| {
                warn(
                    py,
                    "resilient_transport_call transport.rebuild() raised; retrying on \
the existing transport (rebuild is best-effort)",
                )
            });
            Ok(())
        }
    }
}

#[pyfunction]
#[pyo3(name = "_maybe_rebuild_transport")]
fn maybe_rebuild_transport_py(py: Python<'_>, transport: Py<PyAny>) -> PyResult<Py<PyAny>> {
    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        maybe_rebuild_transport(&driven_shared, &transport).await?;
        Python::attach(|py| Ok(py.None()))
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

/// One reading of the spec, taken once so the loop reads it consistently.
struct SpecView {
    host_key: String,
    method_class: String,
    idempotent: bool,
    timeout_seconds: f64,
}

fn read_spec(spec: &Bound<'_, PyAny>) -> PyResult<SpecView> {
    Ok(SpecView {
        host_key: spec.getattr("host_key")?.extract()?,
        method_class: spec.getattr("method_class")?.extract()?,
        idempotent: spec.getattr("idempotent")?.is_truthy()?,
        timeout_seconds: spec.getattr("timeout_ms")?.extract::<f64>()? / 1000.0,
    })
}

fn budget_exhausted_error(py: Python<'_>, detail: &str, view: &SpecView, cause: PyErr) -> PyErr {
    let built = || -> PyResult<PyErr> {
        let cls = py
            .import(CONTRACTS)?
            .getattr("ToolTransportRetryBudgetExhausted")?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("host_key", &view.host_key)?;
        kwargs.set_item("method_class", &view.method_class)?;
        let message = if detail.is_empty() {
            "finalize"
        } else {
            detail
        };
        let raised = PyErr::from_value(cls.call((message,), Some(&kwargs))?);
        raised.set_cause(py, Some(cause));
        Ok(raised)
    };
    match built() {
        Ok(err) => err,
        Err(err) => err,
    }
}

/// Drive one transport call with classify-then-act resilience.
///
/// The single universal retry primitive. It issues the first attempt
/// unconditionally — the budget gates RETRIES, never the first try — then, on
/// failure, classifies and asks the policy, honouring idempotency, the attempt
/// count, the deadline reserve and the bucket. A stale-connection decision
/// rebuilds before retrying. Giving up raises the budget-exhausted error so
/// the caller finalises on best evidence, and a mutating spec is never
/// re-issued at all: the original error surfaces and the caller reads the
/// commit state back.
///
/// With no budget and no backoff base this loop is the same loop a plain
/// attempt count would give.
#[pyfunction]
#[pyo3(
    name = "resilient_transport_call",
    signature = (
        transport,
        spec,
        *,
        policy,
        max_attempts,
        budget = None,
        remaining_seconds_fn = None,
        on_attempt = None,
        sleep = None,
        rng = None,
    )
)]
#[allow(clippy::too_many_arguments)]
fn resilient_transport_call(
    py: Python<'_>,
    transport: Py<PyAny>,
    spec: Py<PyAny>,
    policy: Py<PyAny>,
    max_attempts: i64,
    budget: Option<Py<PyAny>>,
    remaining_seconds_fn: Option<Py<PyAny>>,
    on_attempt: Option<Py<PyAny>>,
    sleep: Option<Py<PyAny>>,
    rng: Option<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    let max_attempts = max_attempts.max(1);
    let view = read_spec(spec.bind(py))?;
    let budget = budget.filter(|held| !held.bind(py).is_none());
    let remaining_seconds_fn = remaining_seconds_fn.filter(|held| !held.bind(py).is_none());
    let on_attempt = on_attempt.filter(|held| !held.bind(py).is_none());
    let rng = rng.filter(|held| !held.bind(py).is_none());
    let do_sleep = match sleep {
        Some(held) if !held.bind(py).is_none() => held,
        _ => py.import("asyncio")?.getattr("sleep")?.unbind(),
    };

    let shared = shared();
    let driven_shared = shared.clone();
    let driven = async move {
        let mut previous_backoff = 0.0_f64;
        let mut last_exc: Option<PyErr> = None;

        for attempt in 1..=max_attempts {
            let called = Python::attach(|py| {
                transport
                    .bind(py)
                    .call_method1("invoke", (spec.bind(py),))
                    .map(Bound::unbind)
            });
            let outcome = match called {
                Ok(awaitable) => await_py(&driven_shared, awaitable).await,
                Err(err) => Err(err),
            };

            let exc = match outcome {
                Ok(response) => {
                    if let Some(budget) = &budget {
                        let awaitable = Python::attach(|py| {
                            budget
                                .bind(py)
                                .call_method1("deposit_success", (view.host_key.as_str(),))
                                .map(Bound::unbind)
                        })?;
                        await_py(&driven_shared, awaitable).await?;
                    }
                    return Ok(response);
                }
                Err(err) => err,
            };

            // An inner layer that already gave up, a cancellation, and
            // anything that is not an ordinary exception all pass straight
            // through: none of them is a failure this loop gets to reinterpret.
            let passthrough = Python::attach(|py| {
                raised_is(py, &exc, "ToolTransportRetryBudgetExhausted")
                    || is_cancellation(py, &exc)
                    || !is_exception(py, &exc)
            });
            if passthrough {
                return Err(exc);
            }

            let error_class = Python::attach(|py| classify(py, &exc.value(py).clone().into_any()))?;
            let is_last_attempt = attempt >= max_attempts;

            // Consult the bucket only where a retry would otherwise be issued.
            // The final attempt has no retry after it, so it never spends a
            // token; a mutation is never retried; a class that is not a
            // candidate never gets that far.
            let budget_is_consultable = budget.is_some()
                && !is_last_attempt
                && view.idempotent
                && RETRYABLE_ERROR_CLASSES.contains(&error_class);
            let mut budget_suppressed = false;
            if budget_is_consultable && let Some(budget) = &budget {
                // A read-only probe. The token is debited only once the policy
                // has returned a retry the loop is committed to issuing —
                // charging before that spends a token on every finalize path.
                let awaitable = Python::attach(|py| {
                    budget
                        .bind(py)
                        .call_method1("would_suppress", (view.host_key.as_str(),))
                        .map(Bound::unbind)
                })?;
                let verdict = await_py(&driven_shared, awaitable).await?;
                budget_suppressed = Python::attach(|py| verdict.bind(py).is_truthy())?;
            }

            // No remaining-time function wired means the budget is UNTRACKED,
            // which is not the same as a tracked budget reading zero: the
            // first leaves the reserve inert, the second refuses the retry.
            let remaining: Option<f64> = match &remaining_seconds_fn {
                None => None,
                Some(reader) => Python::attach(|py| -> PyResult<Option<f64>> {
                    let value = reader.bind(py).call0()?;
                    Ok(if value.is_none() {
                        None
                    } else {
                        Some(value.extract()?)
                    })
                })?,
            };

            let decision = Python::attach(|py| -> PyResult<Py<PyAny>> {
                let kwargs = PyDict::new(py);
                kwargs.set_item("error_class", error_class_member(py, error_class)?)?;
                kwargs.set_item("idempotent", view.idempotent)?;
                kwargs.set_item("attempt", attempt)?;
                kwargs.set_item("max_attempts", max_attempts)?;
                kwargs.set_item("remaining_seconds", remaining)?;
                // The projected next-attempt cost is the next call's full
                // timeout; the policy adds the backoff it draws itself.
                kwargs.set_item("next_call_timeout_seconds", view.timeout_seconds)?;
                kwargs.set_item("previous_backoff_seconds", previous_backoff)?;
                kwargs.set_item(
                    "server_reset_seconds",
                    transport_retry_after_seconds(exc.value(py).clone().into_any())?,
                )?;
                kwargs.set_item("budget_suppressed", budget_suppressed)?;
                kwargs.set_item("rng", rng.as_ref().map(|held| held.bind(py)))?;
                Ok(policy
                    .bind(py)
                    .call_method("decide", (), Some(&kwargs))?
                    .unbind())
            })?;

            // The observer is telemetry. One that raises must never abort the
            // call it was watching — though a cancellation still propagates.
            if let Some(observer) = &on_attempt {
                let observed = Python::attach(|py| -> PyResult<()> {
                    observer.bind(py).call1((
                        attempt,
                        error_class_member(py, error_class)?,
                        decision.bind(py),
                    ))?;
                    Ok(())
                });
                if let Err(err) = observed {
                    if Python::attach(|py| is_cancellation(py, &err)) {
                        return Err(err);
                    }
                    Python::attach(|py| {
                        warn(
                            py,
                            "resilient_transport_call on_attempt observer raised; \
ignoring (telemetry is best-effort)",
                        )
                    });
                }
            }

            let (retryable, finalization_recommended, reason_detail, action, backoff) =
                Python::attach(|py| -> PyResult<(bool, bool, String, String, f64)> {
                    let bound = decision.bind(py);
                    Ok((
                        bound.getattr("retryable")?.is_truthy()?,
                        bound.getattr("finalization_recommended")?.is_truthy()?,
                        bound.getattr("reason_detail")?.extract()?,
                        bound.getattr("action")?.extract::<String>()?,
                        bound.getattr("backoff_seconds")?.extract()?,
                    ))
                })?;

            if !retryable {
                if finalization_recommended {
                    return Err(Python::attach(|py| {
                        budget_exhausted_error(py, &reason_detail, &view, exc)
                    }));
                }
                // An abort surfaces the structural failure unchanged.
                return Err(exc);
            }

            // Only a transport retry re-issues here. Compressing and shrinking
            // belong to the loop that owns the body, not to this wrapper, so
            // such a decision is surfaced rather than blind-retried.
            if action == ResilienceAction::CompressAndRetry.as_str()
                || action == ResilienceAction::ShrinkAndRetry.as_str()
            {
                return Err(exc);
            }

            // From here the loop is committed to a real retry. Every finalize
            // path above returned before this point and therefore never
            // charges the bucket.
            if action == ResilienceAction::RebuildAndRetry.as_str() {
                maybe_rebuild_transport(&driven_shared, &transport).await?;
            }

            previous_backoff = backoff;
            if previous_backoff > 0.0 {
                // A cancel arriving during the sleep means the run was
                // cancelled, and it MUST propagate: issuing another call after
                // cancellation is a side effect nobody asked for. The sleep is
                // the only await between attempts, so letting it out here is
                // enough.
                let awaitable = Python::attach(|py| {
                    do_sleep
                        .bind(py)
                        .call1((previous_backoff,))
                        .map(Bound::unbind)
                })?;
                await_py(&driven_shared, awaitable).await?;
            }

            // The token is debited HERE — after the rebuild and the sleep,
            // immediately before the loop re-issues — so a token is spent if
            // and only if a retry is actually issued. Charging before those
            // awaits leaks a token whenever a cancel lands in either of them:
            // the retry never fires and the host's budget is debited anyway.
            if budget_is_consultable && let Some(budget) = &budget {
                let awaitable = Python::attach(|py| {
                    budget
                        .bind(py)
                        .call_method1("charge", (view.host_key.as_str(),))
                        .map(Bound::unbind)
                })?;
                await_py(&driven_shared, awaitable).await?;
            }
            last_exc = Some(exc);
        }

        // Reached only when the last attempt failed and the policy still said
        // retryable — defensive, since the attempt count normally turns the
        // last failure into a finalize.
        if let Some(err) = last_exc {
            return Err(err);
        }
        Err(Python::attach(|py| {
            let built = || -> PyResult<PyErr> {
                let cls = py.import(CONTRACTS)?.getattr("ToolTransportError")?;
                Ok(PyErr::from_value(cls.call1((
                    "resilient_transport_call exhausted with no error",
                ))?))
            };
            built().unwrap_or_else(|err| err)
        }))
    };
    Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "resilience", "protocore._native.runtime.resilience")?;
    m.add(
        "_TRANSIENT_TIMEOUT_MARKERS",
        PyTuple::new(m.py(), TRANSIENT_TIMEOUT_MARKERS)?,
    )?;
    m.add(
        "_STALE_CONNECTION_MARKERS",
        PyTuple::new(m.py(), STALE_CONNECTION_MARKERS)?,
    )?;
    m.add(
        "_RATE_LIMIT_MARKERS",
        PyTuple::new(m.py(), RATE_LIMIT_MARKERS)?,
    )?;
    m.add(
        "_MAX_HONOURED_RATE_LIMIT_RESET_SECONDS",
        MAX_HONOURED_RATE_LIMIT_RESET_SECONDS,
    )?;
    let reasons: Vec<(&str, &str)> = protocore::runtime::resilience::LLM_REASON_TO_CLASS
        .iter()
        .map(|(reason, class)| (*reason, class.as_str()))
        .collect();
    m.add("LLM_REASON_TO_CLASS", PyTuple::new(m.py(), reasons)?)?;
    let actions: Vec<(&str, &str)> = protocore::runtime::resilience::RETRY_ACTION_FOR_CLASS
        .iter()
        .map(|(class, action)| (class.as_str(), action.as_str()))
        .collect();
    m.add("RETRY_ACTION_FOR_CLASS", PyTuple::new(m.py(), actions)?)?;
    m.add_class::<PyPolicyParams>()?;
    m.add_class::<PyResiliencePolicy>()?;
    m.add_class::<PyTokenBucketRetryBudget>()?;
    m.add_function(wrap_pyfunction!(classified_verdict, &m)?)?;
    m.add_function(wrap_pyfunction!(coerce_positive_seconds, &m)?)?;
    m.add_function(wrap_pyfunction!(any_marker_py, &m)?)?;
    m.add_function(wrap_pyfunction!(reason_to_error_class_py, &m)?)?;
    m.add_function(wrap_pyfunction!(transport_retry_after_seconds, &m)?)?;
    m.add_function(wrap_pyfunction!(classify_transport_error, &m)?)?;
    m.add_function(wrap_pyfunction!(decorrelated_jitter_backoff, &m)?)?;
    m.add_function(wrap_pyfunction!(deadline_finalization_reserve_ok, &m)?)?;
    m.add_function(wrap_pyfunction!(resolve_policy_params, &m)?)?;
    m.add_function(wrap_pyfunction!(maybe_rebuild_transport_py, &m)?)?;
    m.add_function(wrap_pyfunction!(resilient_transport_call, &m)?)?;
    let _ = Settled::value(m.py(), m.py().None())?;
    Ok(())
}
