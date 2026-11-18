// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A frozen, slotted dataclass with a `__post_init__`: the native dataclass
//! of `crate::native_dataclass`, whose constructor hands the bound field
//! values to a function before they are kept (the reference's
//! `__post_init__` writing a field with `object.__setattr__`).

macro_rules! post_init_dataclass {
    ($pystruct:ident, $pyname:literal, $module:literal, $post:path) => {
        #[pyo3::pyclass(frozen, name = $pyname, module = $module)]
        pub(crate) struct $pystruct {
            pub(crate) values: Vec<pyo3::Py<pyo3::PyAny>>,
        }

        impl $pystruct {
            pub(crate) fn spec() -> &'static $crate::types::dataclass::DataclassSpec {
                $crate::types::dataclass::spec($module, $pyname).expect(concat!(
                    "the catalog declares ",
                    $module,
                    ".",
                    $pyname
                ))
            }

            /// The value of field `name`.
            #[allow(
                dead_code,
                reason = "the macro emits it for every class, and not every class reads a field by name"
            )]
            pub(crate) fn field<'py>(
                &self,
                py: pyo3::Python<'py>,
                name: &str,
            ) -> pyo3::Bound<'py, pyo3::PyAny> {
                let index = Self::spec()
                    .fields
                    .iter()
                    .position(|f| f.name == name)
                    .expect("a declared field");
                self.values[index].bind(py).clone()
            }

            /// A new instance from values in field order.
            #[allow(
                dead_code,
                reason = "the macro emits it for every class, and not every class builds one from values"
            )]
            pub(crate) fn of(values: Vec<pyo3::Py<pyo3::PyAny>>) -> Self {
                Self { values }
            }
        }

        #[pyo3::pymethods]
        impl $pystruct {
            #[new]
            #[pyo3(signature = (*args, **kwargs))]
            fn __new__(
                py: pyo3::Python<'_>,
                args: &pyo3::Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>,
            ) -> pyo3::PyResult<Self> {
                Ok(Self {
                    values: $post(
                        py,
                        $crate::types::dataclass::bind_init(py, Self::spec(), args, kwargs)?,
                    )?,
                })
            }

            #[classattr]
            fn __match_args__(
                py: pyo3::Python<'_>,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::types::PyTuple>> {
                let spec = Self::spec();
                Ok(pyo3::types::PyTuple::new(
                    py,
                    spec.fields
                        .iter()
                        .filter(|f| f.init && !f.kw_only)
                        .map(|f| f.name)
                        .collect::<Vec<_>>(),
                )?
                .unbind())
            }

            /// The value of the field `name`, which the class's field
            /// descriptors read.
            fn __protocore_field__(
                &self,
                py: pyo3::Python<'_>,
                name: &str,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                self.__getattr__(py, name)
            }

            fn __getattr__(
                &self,
                py: pyo3::Python<'_>,
                name: &str,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                match Self::spec().fields.iter().position(|f| f.name == name) {
                    Some(index) => Ok(self.values[index].clone_ref(py)),
                    None => Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                        "'{}' object has no attribute '{name}'",
                        $pyname
                    ))),
                }
            }

            fn __setattr__(
                &self,
                py: pyo3::Python<'_>,
                name: &str,
                _value: pyo3::Bound<'_, pyo3::PyAny>,
            ) -> pyo3::PyResult<()> {
                Err($crate::types::dataclass::frozen_error(
                    py,
                    Self::spec(),
                    name,
                    false,
                ))
            }

            fn __delattr__(&self, py: pyo3::Python<'_>, name: &str) -> pyo3::PyResult<()> {
                Err($crate::types::dataclass::frozen_error(
                    py,
                    Self::spec(),
                    name,
                    true,
                ))
            }

            fn __reduce__<'py>(
                slf: &pyo3::Bound<'py, Self>,
            ) -> pyo3::PyResult<(
                pyo3::Bound<'py, pyo3::PyAny>,
                pyo3::Bound<'py, pyo3::types::PyTuple>,
            )> {
                let py = slf.py();
                let spec = Self::spec();
                let args = pyo3::types::PyTuple::new(
                    py,
                    spec.fields
                        .iter()
                        .zip(&slf.get().values)
                        .filter(|(f, _)| f.init && !f.kw_only)
                        .map(|(_, v)| v.bind(py))
                        .collect::<Vec<_>>(),
                )?;
                Ok((slf.get_type().into_any(), args))
            }

            fn __richcmp__(
                slf: &pyo3::Bound<'_, Self>,
                other: &pyo3::Bound<'_, pyo3::PyAny>,
                op: pyo3::pyclass::CompareOp,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                use pyo3::types::PyAnyMethods;
                let py = slf.py();
                if !matches!(
                    op,
                    pyo3::pyclass::CompareOp::Eq | pyo3::pyclass::CompareOp::Ne
                ) || !other.get_type().is(slf.get_type())
                {
                    return Ok(py.NotImplemented());
                }
                let Ok(other) = other.cast::<Self>() else {
                    return Ok(py.NotImplemented());
                };
                let spec = Self::spec();
                let mine = $crate::types::dataclass::compared(py, spec, &slf.get().values)?;
                let theirs = $crate::types::dataclass::compared(py, spec, &other.get().values)?;
                let equal = mine.eq(theirs)?;
                let answer = if matches!(op, pyo3::pyclass::CompareOp::Eq) {
                    equal
                } else {
                    !equal
                };
                Ok(pyo3::types::PyBool::new(py, answer)
                    .to_owned()
                    .into_any()
                    .unbind())
            }

            fn __hash__(&self, py: pyo3::Python<'_>) -> pyo3::PyResult<isize> {
                use pyo3::types::PyAnyMethods;
                $crate::types::dataclass::compared(py, Self::spec(), &self.values)?.hash()
            }

            fn __repr__(&self, py: pyo3::Python<'_>) -> pyo3::PyResult<String> {
                $crate::types::dataclass::repr_of(py, Self::spec(), &self.values)
            }

            /// The field values, which are the caller's objects; frozen, so
            /// a cycle is broken elsewhere, as a tuple's is.
            fn __traverse__(
                &self,
                visit: pyo3::PyVisit<'_>,
            ) -> Result<(), pyo3::PyTraverseError> {
                $crate::gc::guarded(|| $crate::gc::Trace::trace(&self.values, &visit))
            }
        }
    };
}

pub(crate) use post_init_dataclass;
