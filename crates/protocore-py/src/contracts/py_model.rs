// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Shared frozen-model PyO3 wrapper helper.

#[macro_export]
macro_rules! frozen_py_model {
    ($pystruct:ident, $pyname:literal, $module:literal, $ty:ty) => {
        $crate::frozen_py_model!($pystruct, $pyname, $module, $ty, interned = []);
    };
    (
        $pystruct:ident,
        $pyname:literal,
        $module:literal,
        $ty:ty,
        interned = [$(($field:literal, $enum_module:literal, $enum_class:literal)),* $(,)?]
    ) => {
        #[pyclass(frozen, subclass, name = $pyname, module = $module)]
        #[derive(Clone)]
        struct $pystruct {
            inner: $ty,
            given: $crate::compat::GivenFields,
        }

        #[pymethods]
        impl $pystruct {
            #[new]
            #[pyo3(signature = (**kwargs))]
            fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
                let inner: $ty = $crate::compat::load_value($crate::compat::kwargs_to_value(kwargs)?)
                    .map_err(|e| $crate::compat::pydantic_validation_error(py, $pyname, &e))?;
                Ok(Self {
                    inner,
                    given: $crate::compat::GivenFields::from_kwargs(kwargs)?,
                })
            }

            fn __setattr__(
                &self,
                py: Python<'_>,
                _name: &str,
                _value: Bound<'_, PyAny>,
            ) -> PyResult<()> {
                Err($crate::compat::frozen_error(py, $pyname))
            }

            fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
                let dump = $crate::compat::dump_value(&self.inner)?;
                let Some(v) = dump.get(name) else {
                    return Err(pyo3::exceptions::PyAttributeError::new_err(name.to_string()));
                };
                // A field the reference types as an enumeration reads back as
                // that enumeration's interned member, not as the text it
                // serialises to: a caller comparing with `is` against a member
                // would otherwise never match.
                $(
                    if name == $field
                        && let Some(member) = v.as_str()
                    {
                        return $crate::compat::facade_member(
                            py,
                            $enum_module,
                            $enum_class,
                            member,
                        );
                    }
                )*
                let read = $crate::compat::json_to_py(py, v)?;
                $crate::model_meta::as_declared_field(py, read, $pyname, name)
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump(
                slf: PyRef<'_, Self>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<Py<PyAny>> {
                let py = slf.py();
                let dumped = $crate::compat::model_dump(
                    py,
                    &slf.inner,
                    &slf.given,
                    $crate::compat::written_in_python(&slf),
                    args,
                    kwargs,
                )?;
                $crate::compat::respelled_dump(py, slf, dumped)
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump_json(
                slf: PyRef<'_, Self>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<String> {
                let py = slf.py();
                let dumped = $crate::compat::model_dump_json(
                    &slf.inner,
                    &slf.given,
                    $crate::compat::written_in_python(&slf),
                    args,
                    kwargs,
                )?;
                $crate::compat::respelled_document(py, slf, dumped)
            }

            /// Two of these are equal when their content is, the way the
            /// reference compares a frozen record rather than an address.
            fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
                let Ok(own) = other.cast::<Self>() else {
                    return Ok(false);
                };
                Ok($crate::compat::dump_value(&self.inner)?
                    == $crate::compat::dump_value(&own.get().inner)?)
            }

            /// Hash the same content the comparison reads, so a value used as
            /// a key lands where an equal one does.
            fn __hash__(&self) -> PyResult<u64> {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut hasher = DefaultHasher::new();
                $crate::compat::dump_json(&self.inner)?.hash(&mut hasher);
                Ok(hasher.finish())
            }

            /// Hand back an independent record carrying the same content.
            fn __copy__(&self, py: Python<'_>) -> PyResult<Py<Self>> {
                Py::new(py, self.clone())
            }

            #[pyo3(signature = (memo=None))]
            fn __deepcopy__(
                &self,
                py: Python<'_>,
                memo: Option<Bound<'_, PyAny>>,
            ) -> PyResult<Py<Self>> {
                let _ = memo;
                Py::new(py, self.clone())
            }

            #[classmethod]
            fn model_validate(
                cls: &Bound<'_, PyType>,
                obj: Bound<'_, PyAny>,
            ) -> PyResult<Py<Self>> {
                if let Ok(own) = obj.cast::<Self>() {
                    return Ok(own.clone().unbind());
                }
                let inner: $ty = $crate::compat::load_value($crate::compat::py_to_value(&obj)?)
                    .map_err(|e| {
                        $crate::compat::pydantic_validation_error(cls.py(), $pyname, &e)
                    })?;
                let given = $crate::compat::GivenFields::from_py(&obj)?;
                Ok(Py::new(cls.py(), Self { inner, given })?)
            }
        }
    };
}

#[macro_export]
macro_rules! intern_str_enum {
    ($pystruct:ident, $pyname:literal, $module:literal, $ty:ty, $parse:path, $as_str:path, $all:expr) => {
        #[pyclass(frozen, name = $pyname, module = $module)]
        #[derive(Clone, Copy)]
        struct $pystruct {
            inner: $ty,
        }

        #[pymethods]
        impl $pystruct {
            #[new]
            fn new(py: Python<'_>, value: Bound<'_, PyAny>) -> PyResult<Py<Self>> {
                if let Ok(own) = value.cast::<Self>() {
                    return Ok(own.clone().unbind());
                }
                let s: String = if let Ok(v) = value.getattr("value") {
                    v.extract()
                        .unwrap_or_else(|_| value.extract().unwrap_or_default())
                } else {
                    value.extract()?
                };
                let inner = $parse(&s).map_err(|e| pyo3::exceptions::PyValueError::new_err(e))?;
                let m = py
                    .import(
                        $module
                            .replace("protocore.contracts", "protocore._native.contracts")
                            .as_str(),
                    )
                    .or_else(|_| py.import(concat!("protocore._native.", stringify!($pystruct))))?;
                let cls = m.getattr($pyname)?;
                Ok(cls
                    .getattr($as_str(inner))?
                    .cast::<Self>()?
                    .clone()
                    .unbind())
            }

            fn __str__(&self) -> &'static str {
                $as_str(self.inner)
            }
            fn __hash__(&self) -> isize {
                $as_str(self.inner).len() as isize
            }
            fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
                if let Ok(o) = other.cast::<Self>() {
                    return Ok(self.inner == o.get().inner);
                }
                if let Ok(s) = other.extract::<String>() {
                    return Ok($as_str(self.inner) == s);
                }
                Ok(false)
            }
            #[getter]
            fn value(&self) -> &'static str {
                $as_str(self.inner)
            }
        }
    };
}
