// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::exceptions::{PyAttributeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyTuple, PyType};

use protocore::runtime::adaptive_safety_band::{
    AdaptiveBand, AdaptiveBandSnapshot, DEFAULT_HISTORY, DEFAULT_INITIAL, DEFAULT_MAX_BAND,
    DEFAULT_MIN_BAND, DEFAULT_SAFETY_OVERHEAD,
};

use crate::compat::register_submodule;
use crate::coroutine::{NativeCoroutine, Settled, await_py, shared};

fn frozen_instance_error(py: Python<'_>, name: &str) -> PyErr {
    let message = format!("cannot assign to field '{name}'");
    let built = || -> PyResult<PyErr> {
        let cls = py.import("dataclasses")?.getattr("FrozenInstanceError")?;
        Ok(PyErr::from_value(cls.call1((message.clone(),))?))
    };
    built().unwrap_or_else(|_| PyAttributeError::new_err(message))
}

/// A band's state as it is written down and read back.
#[pyclass(
    frozen,
    subclass,
    name = "AdaptiveBandSnapshot",
    module = "protocore.runtime.adaptive_safety_band"
)]
#[derive(Clone)]
pub(crate) struct PyAdaptiveBandSnapshot {
    inner: AdaptiveBandSnapshot,
}

#[pymethods]
impl PyAdaptiveBandSnapshot {
    #[new]
    #[pyo3(signature = (provider, model, ema, observations, min_band, max_band))]
    fn new(
        provider: String,
        model: String,
        ema: i64,
        observations: Vec<i64>,
        min_band: i64,
        max_band: i64,
    ) -> Self {
        Self {
            inner: AdaptiveBandSnapshot {
                provider,
                model,
                ema,
                observations,
                min_band,
                max_band,
            },
        }
    }

    #[getter]
    fn provider(&self) -> String {
        self.inner.provider.clone()
    }

    #[getter]
    fn model(&self) -> String {
        self.inner.model.clone()
    }

    #[getter]
    fn ema(&self) -> i64 {
        self.inner.ema
    }

    /// The observations, as the tuple the reference declares.
    #[getter]
    fn observations(&self, py: Python<'_>) -> PyResult<Py<PyTuple>> {
        Ok(PyTuple::new(py, &self.inner.observations)?.unbind())
    }

    #[getter]
    fn min_band(&self) -> i64 {
        self.inner.min_band
    }

    #[getter]
    fn max_band(&self) -> i64 {
        self.inner.max_band
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, _value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __delattr__(&self, py: Python<'_>, name: &str) -> PyResult<()> {
        Err(frozen_instance_error(py, name))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.inner == o.get().inner)
            .unwrap_or(false)
    }

    fn __hash__(&self) -> u64 {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut hasher = DefaultHasher::new();
        self.inner.provider.hash(&mut hasher);
        self.inner.model.hash(&mut hasher);
        self.inner.ema.hash(&mut hasher);
        self.inner.observations.hash(&mut hasher);
        self.inner.min_band.hash(&mut hasher);
        self.inner.max_band.hash(&mut hasher);
        hasher.finish()
    }

    fn __repr__(&self) -> String {
        format!(
            "AdaptiveBandSnapshot(provider={:?}, model={:?}, ema={}, observations={:?}, min_band={}, max_band={})",
            self.inner.provider,
            self.inner.model,
            self.inner.ema,
            self.inner.observations,
            self.inner.min_band,
            self.inner.max_band
        )
    }
}

/// The store a band uses when nothing else is wired up: bands live in-process.
#[pyclass(
    frozen,
    subclass,
    name = "NullAdaptiveBandStore",
    module = "protocore.runtime.adaptive_safety_band"
)]
pub(crate) struct PyNullAdaptiveBandStore;

#[pymethods]
impl PyNullAdaptiveBandStore {
    #[new]
    fn new() -> Self {
        Self
    }

    #[pyo3(signature = (*, provider, model))]
    fn get(&self, py: Python<'_>, provider: String, model: String) -> PyResult<Py<Settled>> {
        let _ = (provider, model);
        Settled::value(py, py.None())
    }

    fn put(&self, py: Python<'_>, snapshot: Py<PyAny>) -> PyResult<Py<Settled>> {
        let _ = snapshot;
        Settled::value(py, py.None())
    }
}

/// Per-provider, per-model band that learns from estimator drift.
///
/// Safe to share: one lock guards the whole state, and every operation is at
/// worst linear in the observation history, so contention is negligible.
#[pyclass(
    frozen,
    subclass,
    dict,
    name = "AdaptiveSafetyBand",
    module = "protocore.runtime.adaptive_safety_band"
)]
pub(crate) struct PyAdaptiveSafetyBand {
    inner: Mutex<AdaptiveBand>,
    store: Py<PyAny>,
    persist_enabled: bool,
}

impl PyAdaptiveSafetyBand {
    fn build(
        py: Python<'_>,
        provider: String,
        model: String,
        initial: i64,
        min_band: i64,
        max_band: i64,
        history: i64,
        safety_overhead: i64,
        store: Option<Py<PyAny>>,
        persist_enabled: bool,
    ) -> PyResult<Self> {
        let band = AdaptiveBand::new(
            provider,
            model,
            initial,
            min_band,
            max_band,
            history,
            safety_overhead,
        )
        .map_err(PyValueError::new_err)?;
        let store = match store {
            Some(object) if !object.bind(py).is_none() => object,
            _ => Py::new(py, PyNullAdaptiveBandStore)?.into_any(),
        };
        Ok(Self {
            inner: Mutex::new(band),
            store,
            persist_enabled,
        })
    }

    fn locked(&self) -> PyResult<std::sync::MutexGuard<'_, AdaptiveBand>> {
        self.inner
            .lock()
            .map_err(|_| PyValueError::new_err("adaptive band lock poisoned"))
    }
}

#[pymethods]
impl PyAdaptiveSafetyBand {
    #[new]
    #[pyo3(signature = (
        *,
        provider,
        model,
        initial = DEFAULT_INITIAL,
        min_band = DEFAULT_MIN_BAND,
        max_band = DEFAULT_MAX_BAND,
        history = DEFAULT_HISTORY,
        safety_overhead = DEFAULT_SAFETY_OVERHEAD,
        store = None,
        persist_enabled = true,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        py: Python<'_>,
        provider: String,
        model: String,
        initial: i64,
        min_band: i64,
        max_band: i64,
        history: i64,
        safety_overhead: i64,
        store: Option<Py<PyAny>>,
        persist_enabled: bool,
    ) -> PyResult<Self> {
        Self::build(
            py,
            provider,
            model,
            initial,
            min_band,
            max_band,
            history,
            safety_overhead,
            store,
            persist_enabled,
        )
    }

    /// The band as it stands.
    fn current(&self) -> PyResult<i64> {
        Ok(self.locked()?.current())
    }

    #[getter]
    fn provider(&self) -> PyResult<String> {
        Ok(self.locked()?.provider().to_string())
    }

    #[getter]
    fn model(&self) -> PyResult<String> {
        Ok(self.locked()?.model().to_string())
    }

    #[getter]
    fn min_band(&self) -> PyResult<i64> {
        Ok(self.locked()?.min_band())
    }

    #[getter]
    fn max_band(&self) -> PyResult<i64> {
        Ok(self.locked()?.max_band())
    }

    /// Hold a band inside its configured floor and ceiling.
    ///
    /// Every value the band arrives at goes through this, so neither an
    /// observation nor a provider's refusal can drive it outside what the
    /// installation declared.
    #[pyo3(name = "_clamp")]
    fn clamp(&self, value: i64) -> PyResult<i64> {
        Ok(self.locked()?.clamp(value))
    }

    /// The band the observations so far argue for.
    ///
    /// The 95th percentile of what has been seen rather than the average, so
    /// the band tracks the worst under-count and not the typical one, and the
    /// move towards it is smoothed so a single odd call cannot swing it. With
    /// nothing observed the current band stands.
    #[pyo3(name = "_compute_target")]
    fn compute_target(&self) -> PyResult<i64> {
        Ok(self.locked()?.compute_target())
    }

    #[getter]
    fn safety_overhead(&self) -> PyResult<i64> {
        Ok(self.locked()?.safety_overhead())
    }

    /// Record an estimate-against-actual reading from a call that succeeded.
    #[pyo3(signature = (*, estimated, actual))]
    fn observe_actual(&self, estimated: i64, actual: i64) -> PyResult<()> {
        self.locked()?.observe_actual(estimated, actual);
        Ok(())
    }

    /// Widen the band immediately after the provider refuses a request.
    #[pyo3(signature = (
        *,
        requested_max_tokens,
        estimated_prompt,
        provider_reported_total,
        context_window,
    ))]
    fn observe_400(
        &self,
        requested_max_tokens: i64,
        estimated_prompt: i64,
        provider_reported_total: i64,
        context_window: i64,
    ) -> PyResult<()> {
        self.locked()?.observe_400(
            requested_max_tokens,
            estimated_prompt,
            provider_reported_total,
            context_window,
        );
        Ok(())
    }

    fn snapshot(&self, py: Python<'_>) -> PyResult<Py<PyAdaptiveBandSnapshot>> {
        let inner = self.locked()?.snapshot();
        Py::new(py, PyAdaptiveBandSnapshot { inner })
    }

    /// Push the current state to the store.
    ///
    /// A no-op when persistence is switched off — the constructor argument is
    /// the operator's kill switch, and a switch nothing consults is not a
    /// switch.
    ///
    /// The state is read and the lock released BEFORE the store is awaited:
    /// suspending into a host's coroutine while holding the lock that guards
    /// the band would let the next reader wait on the network.
    fn persist(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if !self.persist_enabled {
            return Ok(Settled::value(py, py.None())?.into_any());
        }
        let snapshot = Py::new(
            py,
            PyAdaptiveBandSnapshot {
                inner: self.locked()?.snapshot(),
            },
        )?;
        let store = self.store.clone_ref(py);
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let awaitable = Python::attach(|py| {
                store
                    .bind(py)
                    .call_method1("put", (snapshot,))
                    .map(Bound::unbind)
            })?;
            await_py(&driven_shared, awaitable).await
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }

    /// Read a band back out of the store, or start a fresh one.
    ///
    /// A stored band brings both its value and its observations, so a process
    /// that restarts mid-calibration continues rather than starting over.
    #[classmethod]
    #[pyo3(signature = (
        *,
        provider,
        model,
        store,
        initial = DEFAULT_INITIAL,
        min_band = DEFAULT_MIN_BAND,
        max_band = DEFAULT_MAX_BAND,
        history = DEFAULT_HISTORY,
        safety_overhead = DEFAULT_SAFETY_OVERHEAD,
        persist_enabled = true,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn load_or_create(
        cls: &Bound<'_, PyType>,
        provider: String,
        model: String,
        store: Py<PyAny>,
        initial: i64,
        min_band: i64,
        max_band: i64,
        history: i64,
        safety_overhead: i64,
        persist_enabled: bool,
    ) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let shared = shared();
        let driven_shared = shared.clone();
        let driven = async move {
            let stored: Option<Py<PyAny>> = if persist_enabled {
                let awaitable = Python::attach(|py| -> PyResult<Py<PyAny>> {
                    let kwargs = PyDict::new(py);
                    kwargs.set_item("provider", &provider)?;
                    kwargs.set_item("model", &model)?;
                    Ok(store
                        .bind(py)
                        .call_method("get", (), Some(&kwargs))?
                        .unbind())
                })?;
                let value = await_py(&driven_shared, awaitable).await?;
                Python::attach(|py| {
                    if value.bind(py).is_none() {
                        None
                    } else {
                        Some(value)
                    }
                })
            } else {
                None
            };
            Python::attach(|py| -> PyResult<Py<PyAny>> {
                let seed = match &stored {
                    Some(snapshot) => snapshot.bind(py).getattr("ema")?.extract()?,
                    None => initial,
                };
                let band = Self::build(
                    py,
                    provider,
                    model,
                    seed,
                    min_band,
                    max_band,
                    history,
                    safety_overhead,
                    Some(store),
                    persist_enabled,
                )?;
                if let Some(snapshot) = &stored {
                    let observations: Vec<i64> =
                        snapshot.bind(py).getattr("observations")?.extract()?;
                    band.locked()?.restore_observations(&observations);
                }
                Ok(Py::new(py, band)?.into_any())
            })
        };
        Ok(NativeCoroutine::spawn(py, shared, driven)?.into_any())
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "adaptive_safety_band",
        "protocore._native.runtime.adaptive_safety_band",
    )?;
    m.add_class::<PyAdaptiveBandSnapshot>()?;
    m.add_class::<PyNullAdaptiveBandStore>()?;
    m.add_class::<PyAdaptiveSafetyBand>()?;
    use protocore::runtime::adaptive_safety_band as band;
    m.add("_DEFAULT_INITIAL", band::DEFAULT_INITIAL)?;
    m.add("_DEFAULT_MIN_BAND", band::DEFAULT_MIN_BAND)?;
    m.add("_DEFAULT_MAX_BAND", band::DEFAULT_MAX_BAND)?;
    m.add("_DEFAULT_HISTORY", band::DEFAULT_HISTORY)?;
    m.add("_DEFAULT_SAFETY_OVERHEAD", band::DEFAULT_SAFETY_OVERHEAD)?;
    m.add("_EMA_WEIGHT_PRIOR", band::EMA_WEIGHT_PRIOR)?;
    m.add("_EMA_WEIGHT_NEW", band::EMA_WEIGHT_NEW)?;
    Ok(())
}
