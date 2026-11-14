// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.contracts.middleware`: the lifecycle contract's data.
//!
//! The five models are under the model base over the crate's; the three sets
//! of kinds are frozensets of the facade's own `RegistrationKind` and
//! `LifecycleVerdict`, built on first access; `ANY_SCOPE` is a
//! `LifecycleScope()`; `LifecycleRegistration` is a frozen dataclass whose
//! `handler` is the caller's own callable; `LifecycleDisposer` is the pin's
//! slotted class over a caller's `remove`.

use protocore::contracts::middleware::{
    BLOCKING_VERDICTS, FAIL_CLOSED_KINDS, FAIL_ISOLATED_KINDS, LifecycleContext, LifecycleDecision,
    LifecycleFailure, LifecycleOutcome, LifecycleScope,
};
use protocore::contracts::types::ContractModel;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyTuple};

use crate::bind::contracts_core::support::chain_lazy;
use crate::bind::leaves::facade_attr;
use crate::frozen_py_model;
use crate::native_dataclass;

const MODULE: &str = "protocore.contracts.middleware";

fn checked<T: ContractModel>(value: &T) -> Result<(), String> {
    value.validate()
}

frozen_py_model!(
    PyLifecycleScope,
    "LifecycleScope",
    "protocore.contracts.middleware",
    LifecycleScope,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleScope, "LifecycleScope");
crate::model_pydantic_schema!(PyLifecycleScope);

frozen_py_model!(
    PyLifecycleContext,
    "LifecycleContext",
    "protocore.contracts.middleware",
    LifecycleContext,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleContext, "LifecycleContext");
crate::model_pydantic_schema!(PyLifecycleContext);

frozen_py_model!(
    PyLifecycleDecision,
    "LifecycleDecision",
    "protocore.contracts.middleware",
    LifecycleDecision,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleDecision, "LifecycleDecision");
crate::model_pydantic_schema!(PyLifecycleDecision);

frozen_py_model!(
    PyLifecycleFailure,
    "LifecycleFailure",
    "protocore.contracts.middleware",
    LifecycleFailure,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleFailure, "LifecycleFailure");
crate::model_pydantic_schema!(PyLifecycleFailure);

frozen_py_model!(
    PyLifecycleOutcome,
    "LifecycleOutcome",
    "protocore.contracts.middleware",
    LifecycleOutcome,
    interned = [],
    host = [],
    validate = checked,
);
crate::model_class_meta!(PyLifecycleOutcome, "LifecycleOutcome");
crate::model_pydantic_schema!(PyLifecycleOutcome);

#[pymethods]
impl PyLifecycleScope {
    /// Does this scope admit `context`? (Read off the object's own
    /// attributes, as the reference does.)
    fn matches(slf: &Bound<'_, Self>, context: &Bound<'_, PyAny>) -> PyResult<bool> {
        for name in ["tenant_id", "session_id", "run_id"] {
            let wanted = slf.getattr(name)?;
            if !wanted.is_none() && wanted.ne(context.getattr(name)?)? {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[pymethods]
impl PyLifecycleContext {
    /// Same coordinate and identity, different payload.
    fn with_payload<'py>(
        slf: &Bound<'py, Self>,
        payload: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        let update = PyDict::new(py);
        update.set_item("payload", py.get_type::<PyDict>().call1((payload,))?)?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("update", update)?;
        slf.call_method("model_copy", (), Some(&kwargs))
    }
}

#[pymethods]
impl PyLifecycleOutcome {
    #[getter]
    fn allowed(slf: &Bound<'_, Self>) -> PyResult<bool> {
        let allow = facade_attr(slf.py(), MODULE, "LifecycleVerdict")?.getattr("allow")?;
        Ok(slf.getattr("verdict")?.is(&allow))
    }
}

native_dataclass!(
    PyLifecycleRegistration,
    "LifecycleRegistration",
    "protocore.contracts.middleware"
);

#[pymethods]
impl PyLifecycleRegistration {
    #[getter]
    fn fail_closed(&self, py: Python<'_>) -> PyResult<bool> {
        let kinds = facade_attr(py, MODULE, "FAIL_CLOSED_KINDS")?;
        kinds.contains(self.field(py, "kind"))
    }
}

/// Removes one registration. Calling it twice is not an error.
#[pyclass(name = "LifecycleDisposer", module = "protocore.contracts.middleware")]
struct PyLifecycleDisposer {
    remove: Py<PyAny>,
    disposed: std::sync::atomic::AtomicBool,
    #[pyo3(get, set)]
    owner: Py<PyAny>,
    #[pyo3(get, set)]
    point: Py<PyAny>,
}

crate::gc::gc_class!(PyLifecycleDisposer {
    traverse: [remove, owner, point]
});

#[pymethods]
impl PyLifecycleDisposer {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(args: &Bound<'_, PyTuple>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        crate::types::interpreter::check_method_call(
            args.py(),
            "LifecycleDisposer.__init__",
            "self, remove, *, owner, point",
            args,
            kwargs,
        )?;
        // The signature of the pin's `__init__(self, remove, *, owner, point)`.
        let fail =
            |text: String| PyTypeError::new_err(format!("LifecycleDisposer.__init__() {text}"));
        let mut remove = args.get_item(0).ok();
        if args.len() > 1 {
            return Err(fail(format!(
                "takes 2 positional arguments but {} were given",
                args.len() + 1
            )));
        }
        let (mut owner, mut point) = (None, None);
        if let Some(given) = kwargs {
            for (key, value) in given.iter() {
                match key.extract::<String>()?.as_str() {
                    "remove" if remove.is_none() => remove = Some(value),
                    "remove" => {
                        return Err(fail("got multiple values for argument 'remove'".into()));
                    }
                    "owner" => owner = Some(value),
                    "point" => point = Some(value),
                    other => {
                        return Err(crate::types::interpreter::unexpected_keyword(
                            key.py(),
                            "LifecycleDisposer.__init__",
                            ["self", "remove", "owner", "point"],
                            other,
                        ));
                    }
                }
            }
        }
        let Some(remove) = remove else {
            return Err(fail(
                "missing 1 required positional argument: 'remove'".into(),
            ));
        };
        let missing: Vec<&str> = [("owner", owner.is_none()), ("point", point.is_none())]
            .iter()
            .filter(|(_, absent)| *absent)
            .map(|(name, _)| *name)
            .collect();
        if !missing.is_empty() {
            let named: Vec<String> = missing.iter().map(|n| format!("'{n}'")).collect();
            return Err(fail(format!(
                "missing {} required keyword-only argument{}: {}",
                missing.len(),
                if missing.len() == 1 { "" } else { "s" },
                named.join(" and ")
            )));
        }
        Ok(Self {
            remove: remove.unbind(),
            disposed: std::sync::atomic::AtomicBool::new(false),
            owner: owner.expect("checked").unbind(),
            point: point.expect("checked").unbind(),
        })
    }

    #[classattr]
    fn __slots__(py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, ["_disposed", "_remove", "owner", "point"])?.unbind())
    }

    #[setter(disposed)]
    fn set_disposed(&self, _value: Py<PyAny>) -> PyResult<()> {
        Err(pyo3::exceptions::PyAttributeError::new_err(
            "property 'disposed' of 'LifecycleDisposer' object has no setter",
        ))
    }

    #[getter]
    fn disposed(&self) -> bool {
        self.disposed.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Remove the registration. Returns `True` only on the first call.
    fn __call__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if self
            .disposed
            .swap(true, std::sync::atomic::Ordering::SeqCst)
        {
            return Ok(false.into_pyobject(py)?.to_owned().into_any().unbind());
        }
        self.remove.call0(py)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        let state = if self.disposed() { "disposed" } else { "live" };
        let value = self.point.bind(py).getattr("value")?.str()?;
        Ok(format!(
            "<LifecycleDisposer {}@{} {state}>",
            self.owner.bind(py).str()?,
            value
        ))
    }
}

fn frozen<'py>(
    py: Python<'py>,
    class: &str,
    listed: impl IntoIterator<Item = &'static str>,
) -> PyResult<Py<PyAny>> {
    let class = facade_attr(py, MODULE, class)?;
    let members = listed
        .into_iter()
        .map(|value| class.call1((value,)))
        .collect::<PyResult<Vec<_>>>()?;
    Ok(PyFrozenSet::new(py, &members)?.into_any().unbind())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "BLOCKING_VERDICTS" => Some(frozen(
            py,
            "LifecycleVerdict",
            BLOCKING_VERDICTS.iter().map(|v| v.as_str()),
        )?),
        "FAIL_CLOSED_KINDS" => Some(frozen(
            py,
            "RegistrationKind",
            FAIL_CLOSED_KINDS.iter().map(|k| k.as_str()),
        )?),
        "FAIL_ISOLATED_KINDS" => Some(frozen(
            py,
            "RegistrationKind",
            FAIL_ISOLATED_KINDS.iter().map(|k| k.as_str()),
        )?),
        _ => None,
    })
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add_class::<PyLifecycleScope>()?;
    ns.add_class::<PyLifecycleContext>()?;
    ns.add_class::<PyLifecycleDecision>()?;
    ns.add_class::<PyLifecycleFailure>()?;
    ns.add_class::<PyLifecycleOutcome>()?;
    ns.add_class::<PyLifecycleRegistration>()?;
    ns.add_class::<PyLifecycleDisposer>()?;
    ns.add("ANY_SCOPE", ns.getattr("LifecycleScope")?.call0()?)?;
    chain_lazy(m, MODULE, lazy)?;
    Ok(())
}
