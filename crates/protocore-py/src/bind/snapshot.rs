// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore._rs.contracts.snapshot`: the crate's upcaster chain over the
//! host's own objects, beside the facade's `protocore.contracts.snapshot`.
//!
//! The facade module is the pin's file as it is (a host loads that file on
//! its own, outside the package), so every name of it is the pin's Python and
//! the engine's resume migrates through it. This namespace is the native
//! chain, checked against that module case by case on the golden corpus: the
//! same constants, a native `UpcasterRegistry` whose steps are the crate's
//! built-in steps or any Python callable, `UPCASTERS` (one with the built-in
//! chain), the ten steps, `read_schema_version`, `_open_intent_for` and
//! `migrate_snapshot`, which reads this namespace's `UPCASTERS` when it is
//! called. Every refusal of the schema raises the facade's
//! `SnapshotSchemaError`, the class a host catches.

mod payload;

use protocore::contracts::snapshot::{
    BuiltinUpcaster, PENDING_INTERRUPTS_SNAPSHOT_KEY, RUN_SCOPED_STATE_SNAPSHOT_KEY,
    SNAPSHOT_SCHEMA_KEY, SNAPSHOT_SCHEMA_VERSION, UpcasterRegistry, V5_PENDING_APPROVAL_STATE,
    open_intent_for, read_schema_version as read_version, upgrade_with,
};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyInt, PyModule};

use self::payload::{ChainError, PyPayload};
use super::leaves::add_function;

/// The facade module: its `SnapshotSchemaError` is the class a refusal raises.
const MODULE: &str = "protocore.contracts.snapshot";
/// This namespace: the native chain's own names.
const NATIVE_MODULE: &str = "protocore._rs.contracts.snapshot";

/// A name of this namespace.
fn native_attr<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    py.import(NATIVE_MODULE)?.getattr(name)
}

/// One step of a registry: the crate's, or a host's callable.
enum Step {
    Builtin(BuiltinUpcaster),
    Host(Py<PyAny>),
}

impl Step {
    fn clone_ref(&self, py: Python<'_>) -> Self {
        match self {
            Self::Builtin(step) => Self::Builtin(*step),
            Self::Host(step) => Self::Host(step.clone_ref(py)),
        }
    }

    fn apply<'py>(self, payload: PyPayload<'py>) -> Result<PyPayload<'py>, ChainError> {
        match self {
            Self::Builtin(step) => step.apply(payload),
            Self::Host(step) => {
                let py = payload.0.py();
                Ok(PyPayload(step.bind(py).call1((payload.0,))?))
            }
        }
    }

    fn as_py(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        match self {
            Self::Builtin(step) => Ok(native_attr(py, step.name())?.unbind()),
            Self::Host(step) => Ok(step.clone_ref(py)),
        }
    }
}

/// The chain that brings an older payload forward, one version at a time.
#[pyclass(name = "UpcasterRegistry", module = "protocore._rs.contracts.snapshot")]
pub(crate) struct PyUpcasterRegistry {
    inner: UpcasterRegistry<Step>,
}

/// The host's upcaster functions (a closure may hold the registry).
#[pymethods]
impl PyUpcasterRegistry {
    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        crate::gc::guarded(|| {
            self.inner.steps().values().try_for_each(|step| match step {
                Step::Host(function) => visit.call(function),
                Step::Builtin(_) => Ok(()),
            })
        })
    }

    /// The host's steps go (a registry registered as its own step, or a
    /// step that holds the registry, is a cycle the collector breaks here);
    /// the built-in ones stay.
    fn __clear__(&mut self) {
        let mut kept = UpcasterRegistry::new(self.inner.current_version());
        for (version, step) in self.inner.steps() {
            if let Step::Builtin(builtin) = step {
                let _ = kept.register(*version, Step::Builtin(*builtin));
            }
        }
        drop(std::mem::replace(&mut self.inner, kept));
    }
}

impl PyUpcasterRegistry {
    fn builtin() -> Self {
        let mut inner = UpcasterRegistry::new(SNAPSHOT_SCHEMA_VERSION);
        for step in BuiltinUpcaster::ALL {
            inner
                .register(step.from_version(), Step::Builtin(step))
                .expect("the built-in chain registers every step once");
        }
        Self { inner }
    }
}

/// `registry.upgrade(snapshot)` of a native registry: the table is read on
/// every step and no borrow of the registry is held while a step runs (a
/// host step may register another).
fn upgrade_native<'py>(
    registry: &Bound<'py, PyUpcasterRegistry>,
    snapshot: &Bound<'py, PyAny>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = snapshot.py();
    let current = registry.borrow().inner.current_version();
    upgrade_with(
        current,
        PyPayload(snapshot.clone()),
        |version| {
            Ok(registry
                .borrow()
                .inner
                .steps()
                .get(&version)
                .map(|step| step.clone_ref(py)))
        },
        |step, payload| step.apply(payload),
    )
    .map(|payload| payload.0)
    .map_err(|error| error.into_py(py))
}

#[pymethods]
impl PyUpcasterRegistry {
    #[new]
    fn new(current_version: i64) -> Self {
        Self {
            inner: UpcasterRegistry::new(current_version),
        }
    }

    /// The version this registry upgrades to.
    #[getter]
    fn current_version(&self) -> i64 {
        self.inner.current_version()
    }

    #[getter]
    fn _current_version(&self) -> i64 {
        self.inner.current_version()
    }

    /// A copy of the table: version → step (this namespace's `_vN_to_vM` for
    /// a built-in step).
    #[getter]
    fn _steps<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let table = PyDict::new(py);
        for (version, step) in self.inner.steps() {
            table.set_item(version, step.as_py(py)?)?;
        }
        Ok(table)
    }

    /// Add the step that reads `from_version` and produces the next one.
    fn register(&mut self, from_version: i64, upcaster: Py<PyAny>) -> PyResult<()> {
        self.inner
            .register(from_version, Step::Host(upcaster))
            .map_err(|error| PyValueError::new_err(error.0))
    }

    /// `snapshot` at `current_version`, or raise.
    fn upgrade<'py>(
        slf: &Bound<'py, Self>,
        snapshot: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        upgrade_native(slf, snapshot)
    }
}

/// The version `snapshot` declares, or raise.
#[pyfunction]
fn read_schema_version<'py>(snapshot: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let py = snapshot.py();
    let payload = PyPayload(snapshot.clone());
    let read = read_version(&payload).map_err(|error| error.into_py(py))?;
    if read.present {
        // The value itself, as the reference returns it.
        let dict = snapshot.cast::<PyDict>()?;
        return Ok(dict
            .get_item(SNAPSHOT_SCHEMA_KEY)?
            .expect("a present version field"));
    }
    Ok(PyInt::new(py, 1).into_any())
}

/// The stored intent record for one call, when the payload carries one.
#[pyfunction]
fn _open_intent_for<'py>(
    snapshot: &Bound<'py, PyAny>,
    tool_call_id: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let py = snapshot.py();
    let payload = PyPayload(snapshot.clone());
    if !snapshot.is_instance_of::<PyDict>() {
        return Err(
            ChainError::Input(protocore::contracts::snapshot::UpcasterInputError {
                type_name: snapshot.get_type().name()?.to_string(),
            })
            .into_py(py),
        );
    }
    open_intent_for(&payload, &PyPayload(tool_call_id.clone()))
        .map(|found| found.map(|record| record.0))
        .map_err(|error| error.into_py(py))
}

/// Refuse a snapshot this build cannot read; return the rest at the current
/// version.
#[pyfunction]
#[pyo3(signature = (snapshot, *, registry = None))]
fn migrate_snapshot<'py>(
    snapshot: &Bound<'py, PyAny>,
    registry: Option<&Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let py = snapshot.py();
    let chosen = match registry {
        Some(registry) if registry.is_truthy()? => registry.clone(),
        _ => native_attr(py, "UPCASTERS")?,
    };
    match chosen.cast::<PyUpcasterRegistry>() {
        Ok(native) => upgrade_native(native, snapshot),
        Err(_) => chosen.call_method1("upgrade", (snapshot,)),
    }
}

macro_rules! builtin_steps {
    ($($name:ident => $step:ident),* $(,)?) => {
        $(
            #[pyfunction]
            fn $name<'py>(snapshot: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
                let py = snapshot.py();
                BuiltinUpcaster::$step
                    .apply(PyPayload(snapshot.clone()))
                    .map(|payload| payload.0)
                    .map_err(|error| error.into_py(py))
            }
        )*

        fn add_builtin_steps(ns: &Bound<'_, PyModule>) -> PyResult<()> {
            $(add_function(ns, NATIVE_MODULE, wrap_pyfunction!($name, ns)?)?;)*
            Ok(())
        }
    };
}

builtin_steps! {
    _v1_to_v2 => V1ToV2,
    _v2_to_v3 => V2ToV3,
    _v3_to_v4 => V3ToV4,
    _v4_to_v5 => V4ToV5,
    _v5_to_v6 => V5ToV6,
    _v6_to_v7 => V6ToV7,
    _v7_to_v8 => V7ToV8,
    _v8_to_v9 => V8ToV9,
    _v9_to_v10 => V9ToV10,
    _v10_to_v11 => V10ToV11,
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = crate::surface::namespace::module(m, MODULE)?;
    ns.add("SNAPSHOT_SCHEMA_KEY", SNAPSHOT_SCHEMA_KEY)?;
    ns.add("SNAPSHOT_SCHEMA_VERSION", SNAPSHOT_SCHEMA_VERSION)?;
    ns.add(
        "RUN_SCOPED_STATE_SNAPSHOT_KEY",
        RUN_SCOPED_STATE_SNAPSHOT_KEY,
    )?;
    ns.add(
        "PENDING_INTERRUPTS_SNAPSHOT_KEY",
        PENDING_INTERRUPTS_SNAPSHOT_KEY,
    )?;
    ns.add("_V5_PENDING_APPROVAL_STATE", V5_PENDING_APPROVAL_STATE)?;
    ns.add_class::<PyUpcasterRegistry>()?;
    ns.add("UPCASTERS", Py::new(py, PyUpcasterRegistry::builtin())?)?;
    add_function(
        &ns,
        NATIVE_MODULE,
        wrap_pyfunction!(read_schema_version, &ns)?,
    )?;
    add_function(&ns, NATIVE_MODULE, wrap_pyfunction!(_open_intent_for, &ns)?)?;
    add_function(&ns, NATIVE_MODULE, wrap_pyfunction!(migrate_snapshot, &ns)?)?;
    add_builtin_steps(&ns)
}
