// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The base of a native model: `frozen_py_model!` makes a Rust data type a
//! Python class that answers as a frozen Pydantic model of the pin does -
//! construction and `model_validate` (a `pydantic.ValidationError` on bad
//! input), attribute reads, `model_dump` / `model_dump_json` with the
//! reference's keywords, `model_copy`, `model_fields`, `model_json_schema`,
//! equality, hashing, copying and pickling. What a class declares comes from
//! the generated catalog (`model_catalog.rs`, read off the pin), what a value
//! holds from the Rust type's serde form, and the keyword handling from
//! `pydantic.rs`. A concrete model is its area's: this file only gives it the
//! base.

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
        #[pyclass(frozen, subclass, skip_from_py_object, name = $pyname, module = $module)]
        #[derive(Clone)]
        struct $pystruct {
            inner: $ty,
            given: $crate::types::pydantic::GivenFields,
        }

        #[pymethods]
        impl $pystruct {
            #[new]
            #[pyo3(signature = (**kwargs))]
            fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
                let inner: $ty = $crate::types::pydantic::load_value($crate::types::pydantic::kwargs_to_value(kwargs)?)
                    .map_err(|e| $crate::types::pydantic::pydantic_validation_error(py, $pyname, &e))?;
                Ok(Self {
                    inner,
                    given: $crate::types::pydantic::GivenFields::from_kwargs(kwargs)?,
                })
            }

            fn __setattr__(
                &self,
                py: Python<'_>,
                _name: &str,
                _value: Bound<'_, PyAny>,
            ) -> PyResult<()> {
                Err($crate::types::pydantic::frozen_error(py, $pyname))
            }

            fn __getattr__(&self, py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
                let dump = $crate::types::pydantic::dump_value(&self.inner)?;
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
                        return $crate::types::pydantic::facade_member(
                            py,
                            $enum_module,
                            $enum_class,
                            member,
                        );
                    }
                )*
                let read = $crate::types::pydantic::json_to_py(py, v)?;
                $crate::types::model_meta::as_declared_field(py, read, $pyname, name)
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump(
                slf: PyRef<'_, Self>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<Py<PyAny>> {
                let py = slf.py();
                let dumped = $crate::types::pydantic::model_dump(
                    py,
                    &slf.inner,
                    &slf.given,
                    $crate::types::pydantic::written_in_python(&slf),
                    args,
                    kwargs,
                )?;
                $crate::types::pydantic::respelled_dump(py, slf, dumped)
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn model_dump_json(
                slf: PyRef<'_, Self>,
                args: &Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&Bound<'_, PyDict>>,
            ) -> PyResult<String> {
                let py = slf.py();
                let dumped = $crate::types::pydantic::model_dump_json(
                    &slf.inner,
                    &slf.given,
                    $crate::types::pydantic::written_in_python(&slf),
                    args,
                    kwargs,
                )?;
                $crate::types::pydantic::respelled_document(py, slf, dumped)
            }

            /// Two of these are equal when their content is, the way the
            /// reference compares a frozen record rather than an address.
            fn __eq__(&self, other: Bound<'_, PyAny>) -> PyResult<bool> {
                let Ok(own) = other.cast::<Self>() else {
                    return Ok(false);
                };
                Ok($crate::types::pydantic::dump_value(&self.inner)?
                    == $crate::types::pydantic::dump_value(&own.get().inner)?)
            }

            /// Hash the same content the comparison reads, so a value used as
            /// a key lands where an equal one does.
            fn __hash__(&self) -> PyResult<u64> {
                use std::hash::{DefaultHasher, Hash, Hasher};
                let mut hasher = DefaultHasher::new();
                $crate::types::pydantic::dump_json(&self.inner)?.hash(&mut hasher);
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
                let inner: $ty = $crate::types::pydantic::load_value($crate::types::pydantic::py_to_value(&obj)?)
                    .map_err(|e| {
                        $crate::types::pydantic::pydantic_validation_error(cls.py(), $pyname, &e)
                    })?;
                let given = $crate::types::pydantic::GivenFields::from_py(&obj)?;
                Py::new(cls.py(), Self { inner, given })
            }
        }
    };
}
