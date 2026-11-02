// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use std::sync::Mutex;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyModule, PyType};

use protocore::runtime::usage::TokenUsage;

use crate::compat::register_submodule;

/// The cumulative and this-turn usage breakdown one engine accumulates.
#[pyclass(
    frozen,
    subclass,
    name = "TokenUsage",
    module = "protocore.runtime.usage"
)]
pub(crate) struct PyTokenUsage {
    inner: Mutex<TokenUsage>,
}

impl PyTokenUsage {
    pub(crate) fn read(&self) -> TokenUsage {
        *self.inner.lock().expect("token usage")
    }

    pub(crate) fn wrap(py: Python<'_>, inner: TokenUsage) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                inner: Mutex::new(inner),
            },
        )
    }
}

/// Read a usage accumulator off whatever the caller assigned.
pub(crate) fn usage_from_py(obj: &Bound<'_, PyAny>) -> PyResult<TokenUsage> {
    if let Ok(own) = obj.cast::<PyTokenUsage>() {
        return Ok(own.get().read());
    }
    let value = crate::compat::py_to_value(obj)?;
    Ok(TokenUsage::from_value(&value))
}

#[pymethods]
impl PyTokenUsage {
    #[new]
    #[pyo3(signature = (
        input_tokens=0,
        output_tokens=0,
        cache_read_tokens=0,
        cache_creation_tokens=0,
        this_turn_input=0,
        this_turn_output=0,
        this_turn_cache_read=0,
        this_turn_cache_creation=0,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        input_tokens: i64,
        output_tokens: i64,
        cache_read_tokens: i64,
        cache_creation_tokens: i64,
        this_turn_input: i64,
        this_turn_output: i64,
        this_turn_cache_read: i64,
        this_turn_cache_creation: i64,
    ) -> Self {
        Self {
            inner: Mutex::new(TokenUsage {
                input_tokens,
                output_tokens,
                cache_read_tokens,
                cache_creation_tokens,
                this_turn_input,
                this_turn_output,
                this_turn_cache_read,
                this_turn_cache_creation,
            }),
        }
    }

    #[getter]
    fn input_tokens(&self) -> i64 {
        self.read().input_tokens
    }
    #[setter]
    fn set_input_tokens(&self, value: i64) {
        self.inner.lock().expect("token usage").input_tokens = value;
    }
    #[getter]
    fn output_tokens(&self) -> i64 {
        self.read().output_tokens
    }
    #[setter]
    fn set_output_tokens(&self, value: i64) {
        self.inner.lock().expect("token usage").output_tokens = value;
    }
    #[getter]
    fn cache_read_tokens(&self) -> i64 {
        self.read().cache_read_tokens
    }
    #[setter]
    fn set_cache_read_tokens(&self, value: i64) {
        self.inner.lock().expect("token usage").cache_read_tokens = value;
    }
    #[getter]
    fn cache_creation_tokens(&self) -> i64 {
        self.read().cache_creation_tokens
    }
    #[setter]
    fn set_cache_creation_tokens(&self, value: i64) {
        self.inner
            .lock()
            .expect("token usage")
            .cache_creation_tokens = value;
    }
    #[getter]
    fn this_turn_input(&self) -> i64 {
        self.read().this_turn_input
    }
    #[setter]
    fn set_this_turn_input(&self, value: i64) {
        self.inner.lock().expect("token usage").this_turn_input = value;
    }
    #[getter]
    fn this_turn_output(&self) -> i64 {
        self.read().this_turn_output
    }
    #[setter]
    fn set_this_turn_output(&self, value: i64) {
        self.inner.lock().expect("token usage").this_turn_output = value;
    }
    #[getter]
    fn this_turn_cache_read(&self) -> i64 {
        self.read().this_turn_cache_read
    }
    #[setter]
    fn set_this_turn_cache_read(&self, value: i64) {
        self.inner.lock().expect("token usage").this_turn_cache_read = value;
    }
    #[getter]
    fn this_turn_cache_creation(&self) -> i64 {
        self.read().this_turn_cache_creation
    }
    #[setter]
    fn set_this_turn_cache_creation(&self, value: i64) {
        self.inner
            .lock()
            .expect("token usage")
            .this_turn_cache_creation = value;
    }

    #[pyo3(signature = (*, input_tokens=0, output_tokens=0, cache_read_tokens=0, cache_creation_tokens=0))]
    fn add(
        &self,
        input_tokens: i64,
        output_tokens: i64,
        cache_read_tokens: i64,
        cache_creation_tokens: i64,
    ) {
        self.inner.lock().expect("token usage").add(
            input_tokens,
            output_tokens,
            cache_read_tokens,
            cache_creation_tokens,
        );
    }

    fn reset_turn(&self) {
        self.inner.lock().expect("token usage").reset_turn();
    }

    fn this_turn_total(&self) -> i64 {
        self.read().this_turn_total()
    }

    /// Cache hit rate in `[0, 1]` for this turn.
    fn this_turn_cache_hit_rate(&self) -> f64 {
        self.read().this_turn_cache_hit_rate()
    }

    fn to_dict(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let out = PyDict::new(py);
        for (key, value) in self.read().to_map() {
            out.set_item(key, value)?;
        }
        Ok(out.into_any().unbind())
    }

    #[classmethod]
    fn from_dict(cls: &Bound<'_, PyType>, data: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
        let value = crate::compat::py_to_value(&data)?;
        Self::wrap(cls.py(), TokenUsage::from_value(&value))
    }

    fn __eq__(&self, other: Bound<'_, PyAny>) -> bool {
        other
            .cast::<Self>()
            .map(|o| self.read() == o.get().read())
            .unwrap_or(false)
    }

    fn __repr__(&self) -> String {
        let usage = self.read();
        format!(
            "TokenUsage(input_tokens={}, output_tokens={}, cache_read_tokens={}, \
             cache_creation_tokens={}, this_turn_input={}, this_turn_output={}, \
             this_turn_cache_read={}, this_turn_cache_creation={})",
            usage.input_tokens,
            usage.output_tokens,
            usage.cache_read_tokens,
            usage.cache_creation_tokens,
            usage.this_turn_input,
            usage.this_turn_output,
            usage.this_turn_cache_read,
            usage.this_turn_cache_creation,
        )
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(parent, "usage", "protocore._native.runtime.usage")?;
    m.add_class::<PyTokenUsage>()?;
    Ok(())
}
