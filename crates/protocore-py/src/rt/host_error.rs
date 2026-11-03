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

use protocore::contracts::llm::{LlmError, LlmErrorKind, ProviderFailure, ProviderFailureReason};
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
/// GIL: `retryable` as the instance settled it, `classified` (a
/// `ProviderFailure`), and the sizes of a context-window rejection. An
/// attribute that is missing or of another type reads as unset.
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
    let classified = obj
        .getattr("classified")
        .ok()
        .filter(|v| !v.is_none())
        .and_then(|c| {
            let reason = c.getattr("reason").ok()?;
            let reason: String = reason
                .getattr("value")
                .and_then(|v| v.extract())
                .or_else(|_| reason.extract())
                .ok()?;
            let reason: ProviderFailureReason = reason.parse().ok()?;
            let mut failure = ProviderFailure::new(
                reason,
                opt!(c, "retryable", bool).unwrap_or(false),
                opt!(c, "provider_message", String).unwrap_or_default(),
            );
            failure.should_fallback = opt!(c, "should_fallback", bool).unwrap_or(false);
            failure.retry_after_seconds = opt!(c, "retry_after_seconds", f64);
            Some(failure)
        });
    let mut error = LlmError::new(kind, message, opt!(obj, "retryable", bool), classified);
    error.context_window = opt!(obj, "context_window", i64);
    error.input_tokens = opt!(obj, "input_tokens", i64);
    error.requested_output_tokens = opt!(obj, "requested_output_tokens", i64);
    error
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
