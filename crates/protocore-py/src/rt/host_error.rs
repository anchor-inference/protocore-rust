// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a call into the host can end with, besides its value, and how an
//! exception crosses the turn.
//!
//! An exception the host raised becomes a [`PortError`] whose `origin` is the
//! exception object itself ([`PyOrigin`]); raising it again on the way out
//! ([`port_error_into_py`]) gives the host that very object back, so
//! `pytest.raises(MyToolError)` sees its own type and traceback. The class
//! chain and the message are taken too, so the turn can match `except`
//! clauses by name without the GIL.
//!
//! [`HostError`] adds what only the bridge can fail with: the host's loop
//! closed, nobody serves the drive any more, the GIL asked for under a native
//! lock.

use std::sync::Arc;

use protocore::contracts::llm::{
    ClassifiedFields, LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason, WindowSizes,
};
use protocore::exec::cancel::IsCancelled;
use protocore::ports::{HostValue, PortError, Raised};
use pyo3::exceptions::{PyBaseException, PyException, PyRuntimeError};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyTuple, PyType};

pyo3::create_exception!(
    protocore.native,
    HostLoopClosed,
    PyRuntimeError,
    "The host's event loop closed while the native turn was waiting for it."
);

pyo3::create_exception!(
    protocore.native,
    DriveClosed,
    PyRuntimeError,
    "The native drive was closed: nobody serves the turn's call any more."
);

/// The class chain of [`HostLoopClosed`].
const LOOP_CLOSED_CLASSES: &[&str] = &[
    "protocore.native.HostLoopClosed",
    "builtins.RuntimeError",
    "builtins.Exception",
    "builtins.BaseException",
];
/// The class chain of [`DriveClosed`].
const DRIVE_CLOSED_CLASSES: &[&str] = &[
    "protocore.native.DriveClosed",
    "builtins.RuntimeError",
    "builtins.Exception",
    "builtins.BaseException",
];
const LOCK_ORDER_CLASSES: &[&str] = &[
    "builtins.RuntimeError",
    "builtins.Exception",
    "builtins.BaseException",
];

/// A Python exception object carried in [`Raised::origin`].
pub(crate) struct PyOrigin(pub(crate) Py<PyAny>);

/// How a call into the host failed.
#[derive(Debug)]
pub(crate) enum HostError {
    /// The host raised, or a port failed: the contract's error.
    Port(PortError),
    /// The host's loop closed or went away with the call pending.
    LoopClosed,
    /// The drive was closed or its consumer is gone: nobody serves the call.
    Closed,
    /// The GIL was asked for while the thread held native locks.
    LockOrder { held: u32 },
}

impl IsCancelled for HostError {
    fn is_cancelled(&self) -> bool {
        matches!(self, HostError::Port(e) if e.is_cancelled())
    }
}

impl HostError {
    /// The contract's error for this; needs no GIL.
    pub(crate) fn into_port(self) -> PortError {
        match self {
            HostError::Port(err) => err,
            HostError::LoopClosed => PortError::exception(
                LOOP_CLOSED_CLASSES.iter().copied(),
                "the host's event loop closed with a call of the turn pending",
            ),
            HostError::Closed => PortError::exception(
                DRIVE_CLOSED_CLASSES.iter().copied(),
                "the native drive is closed: nobody serves the call",
            ),
            HostError::LockOrder { held } => PortError::exception(
                LOCK_ORDER_CLASSES.iter().copied(),
                format!("the GIL was asked for while the thread holds {held} native lock(s)"),
            ),
        }
    }
}

impl From<PortError> for HostError {
    fn from(err: PortError) -> Self {
        HostError::Port(err)
    }
}

static CANCELLED_ERROR: PyOnceLock<Py<PyType>> = PyOnceLock::new();

/// `asyncio.CancelledError`.
pub(crate) fn cancelled_error_type(py: Python<'_>) -> PyResult<&Bound<'_, PyType>> {
    CANCELLED_ERROR
        .get_or_try_init(py, || {
            py.import("asyncio")?
                .getattr("CancelledError")?
                .cast_into::<PyType>()
                .map(Bound::unbind)
                .map_err(PyErr::from)
        })
        .map(|t| t.bind(py))
}

/// Whether `err` is an `asyncio.CancelledError`.
pub(crate) fn is_cancelled(py: Python<'_>, err: &PyErr) -> bool {
    match cancelled_error_type(py) {
        Ok(t) => err.value(py).is_instance(t).unwrap_or(false),
        Err(_) => false,
    }
}

/// A fresh `asyncio.CancelledError()`.
pub(crate) fn new_cancelled(py: Python<'_>) -> PyErr {
    match cancelled_error_type(py).and_then(|t| t.call0()) {
        Ok(value) => PyErr::from_value(value),
        Err(err) => err,
    }
}

fn qualname(cls: &Bound<'_, PyAny>) -> Option<String> {
    let module: String = cls.getattr("__module__").ok()?.extract().ok()?;
    let name: String = cls.getattr("__qualname__").ok()?.extract().ok()?;
    Some(format!("{module}.{name}"))
}

/// A host `LLMError` (`protocore/contracts/llm.py`) read attribute by
/// attribute, on the loop's thread, so the turn reads its verdict without the
/// GIL: `retryable` as the instance settled it, the sizes of a context-window
/// rejection, and `classified` twice - typed as `provider_failure_of` reads
/// it (a `ProviderFailure` as it is, any other verdict object lifted field
/// by field with a reason outside the enumeration read as `unknown`,
/// `_lift_verdict`), and field by field as the terminal's `error` event
/// reports it. An attribute that is missing or of another type reads as
/// unset.
fn llm_error_from_py(
    value: &Bound<'_, PyBaseException>,
    kind: LlmErrorKind,
    message: String,
) -> LlmError {
    macro_rules! opt {
        ($obj:expr, $name:expr, $t:ty) => {
            $obj.getattr($name)
                .ok()
                .filter(|v| !v.is_none())
                .and_then(|v| v.extract::<$t>().ok())
        };
    }
    let obj = value.as_any();
    let verdict = obj.getattr("classified").ok().filter(|v| !v.is_none());
    let (classified, fields) = match &verdict {
        None => (None, None),
        Some(verdict) => {
            let fields = classified_fields(verdict);
            let typed = if is_provider_failure(verdict) {
                provider_failure_from_py(verdict)
            } else {
                let error_retryable = obj
                    .getattr("retryable")
                    .ok()
                    .and_then(|v| v.is_truthy().ok())
                    .unwrap_or(false);
                lifted_verdict(verdict, error_retryable)
            };
            (typed, Some(fields))
        }
    };
    let mut error = LlmError::new(kind, message, opt!(obj, "retryable", bool), classified);
    error.classified_fields = fields.map(Box::new);
    let sizes = WindowSizes {
        context_window: opt!(obj, "context_window", i64),
        input_tokens: opt!(obj, "input_tokens", i64),
        requested_output_tokens: opt!(obj, "requested_output_tokens", i64),
    };
    if sizes != WindowSizes::default() {
        error.window = Some(Box::new(sizes));
    }
    error
}

/// `str(getattr(value, "value", value))`: the wire string of an enum member,
/// or the text of anything else.
fn wire_string(value: &Bound<'_, PyAny>) -> Option<String> {
    let inner = value.getattr("value").unwrap_or_else(|_| value.clone());
    match inner.extract::<String>() {
        Ok(text) => Some(text),
        Err(_) => inner.str().ok().map(|text| text.to_string()),
    }
}

/// The verdict's fields as the terminal's `error` event reads them
/// (`query.py:6396-6411`): the reason when it is not `None`, and
/// `bool(flag)` for each flag that is not `None`.
fn classified_fields(verdict: &Bound<'_, PyAny>) -> ClassifiedFields {
    let flag = |name: &str| {
        verdict
            .getattr(name)
            .ok()
            .filter(|v| !v.is_none())
            .and_then(|v| v.is_truthy().ok())
    };
    ClassifiedFields {
        // `getattr(reason, "value", reason)`, the value itself: an HTTP
        // status stays a number on the wire.
        reason: verdict
            .getattr("reason")
            .ok()
            .filter(|v| !v.is_none())
            .map(|reason| reason.getattr("value").unwrap_or(reason))
            .map(|reason| {
                crate::types::pydantic::py_to_value(&reason).unwrap_or_else(|_| {
                    // The pin puts the object itself into the event's
                    // payload; a JSON payload cannot hold it, so its text
                    // goes there, and the host is told.
                    let text = reason.str().map(|t| t.to_string()).unwrap_or_default();
                    tracing::warn!(
                        target: "protocore.runtime.query",
                        "DIAG query.classified_reason_not_data type={} - the error event carries str(reason) \
                         where the reference carries the object; give the verdict a reason that is JSON data",
                        reason.get_type().name().map(|n| n.to_string()).unwrap_or_default()
                    );
                    serde_json::Value::from(text)
                })
            }),
        retryable: flag("retryable"),
        should_compress: flag("should_compress"),
        should_fallback: flag("should_fallback"),
    }
}

/// Whether the verdict is the contract's own `ProviderFailure`.
fn is_provider_failure(verdict: &Bound<'_, PyAny>) -> bool {
    verdict
        .py()
        .import("protocore.contracts.llm")
        .and_then(|m| m.getattr("ProviderFailure"))
        .and_then(|class| verdict.is_instance(&class))
        .unwrap_or(false)
}

/// A `ProviderFailure` of the host, read as it is.
fn provider_failure_from_py(verdict: &Bound<'_, PyAny>) -> Option<ProviderFailure> {
    macro_rules! opt {
        ($name:expr, $t:ty) => {
            verdict
                .getattr($name)
                .ok()
                .filter(|v| !v.is_none())
                .and_then(|v| v.extract::<$t>().ok())
        };
    }
    let reason: ProviderFailureReason = wire_string(&verdict.getattr("reason").ok()?)?
        .parse()
        .ok()?;
    let mut failure = ProviderFailure::new(
        reason,
        opt!("retryable", bool).unwrap_or(false),
        opt!("provider_message", String).unwrap_or_default(),
    );
    failure.should_fallback = opt!("should_fallback", bool).unwrap_or(false);
    failure.retry_after_seconds = opt!("retry_after_seconds", f64);
    Some(failure)
}

/// `_lift_verdict(exc, verdict)` (`contracts/llm.py:906`) over a verdict
/// object of the adapter's own type: its fields as the contract's lift reads
/// them (`retryable` only when it is a `bool`, a wait in seconds from a
/// number or a string but never a `bool`, the message only when it is a
/// string).
fn lifted_verdict(verdict: &Bound<'_, PyAny>, error_retryable: bool) -> Option<ProviderFailure> {
    use pyo3::types::{PyBool, PyFloat, PyInt, PyString};
    use serde_json::{Map, Value};
    let attr = |name: &str| verdict.getattr(name).ok().filter(|v| !v.is_none());
    let reason = wire_string(&attr("reason")?)?;
    let mut fields = Map::new();
    fields.insert("reason".into(), Value::from(reason));
    if let Some(flag) = attr("retryable").filter(|v| v.is_instance_of::<PyBool>()) {
        fields.insert(
            "retryable".into(),
            Value::Bool(flag.is_truthy().unwrap_or(false)),
        );
    }
    if let Some(flag) = attr("should_fallback") {
        fields.insert(
            "should_fallback".into(),
            Value::Bool(flag.is_truthy().unwrap_or(false)),
        );
    }
    // A number is read here, not through the fields: JSON holds no `inf`,
    // and `_positive_seconds(float("inf"))` is `inf` (`contracts/llm.py:895`).
    let mut number_wait: Option<f64> = None;
    if let Some(wait) = attr("retry_after_seconds").filter(|v| !v.is_instance_of::<PyBool>()) {
        if wait.is_instance_of::<PyString>() {
            if let Ok(text) = wait.extract::<String>() {
                fields.insert("retry_after_seconds".into(), Value::from(text));
            }
        } else if (wait.is_instance_of::<PyInt>() || wait.is_instance_of::<PyFloat>())
            && let Ok(seconds) = wait.extract::<f64>()
        {
            number_wait = Some(seconds);
        }
    }
    if let Some(text) = attr("provider_message").and_then(|m| {
        m.is_instance_of::<PyString>()
            .then(|| m.extract::<String>().ok())
            .flatten()
    }) {
        fields.insert("provider_message".into(), Value::from(text));
    }
    let mut lifted = protocore::contracts::llm::lift_verdict(error_retryable, &fields)?;
    if let Some(seconds) = number_wait {
        // `seconds > 0.0`: a NaN is no wait, as in the reference.
        lifted.retry_after_seconds = (seconds > 0.0).then_some(seconds);
    }
    Some(lifted)
}

/// An exception the host raised, as the contract's error: class chain,
/// message, and the object itself.
pub(crate) fn port_error_from_py(py: Python<'_>, err: PyErr) -> PortError {
    let value = err.value(py).clone();
    let classes: Vec<String> = value
        .get_type()
        .getattr("__mro__")
        .ok()
        .and_then(|m| m.cast_into::<PyTuple>().ok())
        .map(|mro| {
            mro.iter()
                .filter_map(|c| qualname(&c))
                .filter(|q| q != "builtins.object")
                .collect()
        })
        .unwrap_or_default();
    let message = value.str().map(|s| s.to_string()).unwrap_or_default();
    let mut raised = Raised::new(classes, Arc::<str>::from(message.clone()));
    if let Some(kind) = LlmErrorKind::of_raised(&raised) {
        raised = raised.with_native(Arc::new(llm_error_from_py(&value, kind, message)));
    }
    let raised = raised.with_origin(HostValue::new(PyOrigin(value.into_any().unbind())));
    if is_cancelled(py, &err) {
        PortError::Cancelled(raised)
    } else if err.is_instance_of::<PyException>(py) {
        PortError::Exception(raised)
    } else {
        PortError::Base(raised)
    }
}

/// The Python exception for a contract error: the host's own object when
/// it raised one, otherwise an instance of the first class of its chain that
/// can be imported, made with its message.
pub(crate) fn port_error_into_py(py: Python<'_>, err: &PortError) -> PyErr {
    let raised = err.raised();
    if let Some(origin) = raised.origin().and_then(|o| o.downcast_ref::<PyOrigin>()) {
        return PyErr::from_value(origin.0.bind(py).clone());
    }
    for class in raised.classes() {
        let Some((module, name)) = class.rsplit_once('.') else {
            continue;
        };
        let Ok(found) = py.import(module).and_then(|m| m.getattr(name)) else {
            continue;
        };
        let Ok(cls) = found.cast_into::<PyType>() else {
            continue;
        };
        if !cls.is_subclass_of::<PyBaseException>().unwrap_or(false) {
            continue;
        }
        let made = if raised.message().is_empty() {
            cls.call0()
        } else {
            cls.call1((raised.message(),))
        };
        if let Ok(value) = made {
            return PyErr::from_value(value);
        }
    }
    match err {
        PortError::Cancelled(_) => new_cancelled(py),
        _ => PyRuntimeError::new_err(raised.to_string()),
    }
}

/// The native reading of a host exception, for the bridge's tests (feature
/// `rt-testing`).
#[cfg(feature = "rt-testing")]
pub(crate) mod testing {
    use pyo3::prelude::*;

    use super::{LlmError, port_error_from_py};

    /// `_read_llm_error(exc)`: what the turn reads of the host's `LLMError`
    /// `exc` without the GIL - `(reason, retryable, retry_after_seconds,
    /// provider_message)` of its typed verdict, `None` without one.
    #[pyfunction]
    pub(crate) fn _read_llm_error(
        py: Python<'_>,
        exc: &Bound<'_, PyAny>,
    ) -> Option<(String, bool, Option<f64>, String)> {
        let err = port_error_from_py(py, PyErr::from_value(exc.clone()));
        let error = err.raised().native()?.downcast_ref::<LlmError>()?;
        let verdict = error.classified.as_ref()?;
        Some((
            serde_json::to_value(verdict.reason)
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_default(),
            verdict.retryable,
            verdict.retry_after_seconds,
            verdict.provider_message.clone(),
        ))
    }
}
