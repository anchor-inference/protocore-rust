// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A mutable dataclass of the pin as a native class.
//!
//! `types::dataclass::native_dataclass!` builds the frozen ones. The
//! dataclasses of this area that are not frozen (`RunScopedState`,
//! `RecoveryBudget`, the run's streak records) are built here the same way:
//! the dataclass `__init__` over the catalog's fields and defaults
//! (`bind_init`), fields read and assigned by name, equality over the compare
//! fields, no hash (a dataclass with `eq` and without `frozen`), the
//! dataclass `repr`, `__match_args__`, pickling and copying by field. Every
//! field is the Python object it was given, so identity holds and a
//! container changed in place is the container the instance holds.

/// `mutable_dataclass!(PyName, "Name", "module", (dict | slots); (index, getter, setter), ...)`.
///
/// The instance holds `values` in the catalog's field order. A second
/// `#[pymethods]` block adds the class's own methods.
macro_rules! mutable_dataclass {
    (@class $pystruct:ident, $pyname:literal, $module:literal, (dict, native)) => {
        #[pyo3::pyclass(name = $pyname, module = $module, subclass, dict, weakref)]
        pub(crate) struct $pystruct {
            pub(crate) values: Vec<pyo3::Py<pyo3::PyAny>>,
            native: pyo3::sync::PyOnceLock<Box<dyn std::any::Any + Send + Sync>>,
        }

        impl $pystruct {
            fn with_values(values: Vec<pyo3::Py<pyo3::PyAny>>) -> Self {
                Self {
                    values,
                    native: pyo3::sync::PyOnceLock::new(),
                }
            }

            /// Bring into the fields what only the native handle holds, as the
            /// fields' getters read it, before the fields are read by value.
            fn refresh_fields(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<()> {
                <Self as $crate::bind::contracts_core::dataclass::HeldFields>::refresh(slf)
            }

            /// The native handle the class keeps beside its fields.
            pub(crate) fn native<T: std::any::Any + Send + Sync>(
                &self,
                py: pyo3::Python<'_>,
                make: impl FnOnce() -> T,
            ) -> &T {
                self.native
                    .get_or_init(py, || Box::new(make()))
                    .downcast_ref::<T>()
                    .expect("the handle is of one type")
            }
        }
    };
    (@class $pystruct:ident, $pyname:literal, $module:literal, (dict)) => {
        #[pyo3::pyclass(name = $pyname, module = $module, subclass, dict)]
        pub(crate) struct $pystruct {
            pub(crate) values: Vec<pyo3::Py<pyo3::PyAny>>,
        }

        impl $pystruct {
            fn with_values(values: Vec<pyo3::Py<pyo3::PyAny>>) -> Self {
                Self { values }
            }

            fn refresh_fields(_: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<()> {
                Ok(())
            }
        }
    };
    (@class $pystruct:ident, $pyname:literal, $module:literal, (slots)) => {
        #[pyo3::pyclass(name = $pyname, module = $module, subclass)]
        pub(crate) struct $pystruct {
            pub(crate) values: Vec<pyo3::Py<pyo3::PyAny>>,
        }

        impl $pystruct {
            fn with_values(values: Vec<pyo3::Py<pyo3::PyAny>>) -> Self {
                Self { values }
            }

            fn refresh_fields(_: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<()> {
                Ok(())
            }
        }
    };
    (
        $pystruct:ident, $pyname:literal, $module:literal, $attrs:tt;
        $(($index:expr, $getter:ident, $setter:ident)),* $(,)?
    ) => {
        $crate::bind::contracts_core::dataclass::mutable_dataclass!(@class $pystruct, $pyname, $module, $attrs);

        impl $pystruct {
            pub(crate) fn spec() -> &'static $crate::types::dataclass::DataclassSpec {
                $crate::types::dataclass::spec($module, $pyname).expect(concat!(
                    "the catalog declares ", $module, ".", $pyname
                ))
            }

            /// The hooks an owner of instances installed, if any
            /// ([`Hooks`](crate::bind::contracts_stores::mutable::Hooks)):
            /// with them, a field read (and `==`, `repr`, pickling) first
            /// takes in what `refresh` answers, and a field assignment is
            /// told to `written`, and undone when `written` refuses it.
            #[allow(dead_code, reason = "a class whose owner installs no hooks")]
            pub(crate) fn hooks(
            ) -> &'static std::sync::OnceLock<$crate::bind::contracts_stores::mutable::Hooks> {
                static HOOKS: std::sync::OnceLock<$crate::bind::contracts_stores::mutable::Hooks> =
                    std::sync::OnceLock::new();
                &HOOKS
            }

            /// Take in the values the hooks say the fields hold now.
            fn refresh_owned(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<()> {
                let Some(hooks) = Self::hooks().get() else {
                    return Ok(());
                };
                let Some(values) = (hooks.refresh)(slf.as_any())? else {
                    return Ok(());
                };
                let spec = Self::spec();
                // What the fields held is let go after the borrow ends.
                let mut replaced = Vec::with_capacity(values.len());
                {
                    let mut this = slf.borrow_mut();
                    for (name, value) in values {
                        if let Some(index) = spec.fields.iter().position(|f| f.name == name) {
                            replaced.push(std::mem::replace(&mut this.values[index], value));
                        }
                    }
                }
                drop(replaced);
                Ok(())
            }

            /// Tell the hooks field `index` was assigned `value`; the field
            /// keeps what it had when they refuse it.
            fn assign_owned(
                slf: &pyo3::Bound<'_, Self>,
                index: usize,
                value: pyo3::Py<pyo3::PyAny>,
            ) -> pyo3::PyResult<()> {
                let old = std::mem::replace(&mut slf.borrow_mut().values[index], value);
                let Some(hooks) = Self::hooks().get() else {
                    return Ok(());
                };
                let py = slf.py();
                let values: Vec<(&'static str, Option<pyo3::Py<pyo3::PyAny>>)> = {
                    let this = slf.borrow();
                    Self::spec()
                        .fields
                        .iter()
                        .zip(&this.values)
                        .map(|(f, v)| (f.name, Some(v.clone_ref(py))))
                        .collect()
                };
                if let Err(error) = (hooks.written)(slf.as_any(), &values) {
                    let new = std::mem::replace(&mut slf.borrow_mut().values[index], old);
                    drop(new);
                    return Err(error);
                }
                Ok(())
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
                Ok(Self::with_values($crate::types::dataclass::bind_init(
                    py,
                    Self::spec(),
                    args,
                    kwargs,
                )?))
            }

            #[classattr]
            fn __match_args__(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::types::PyTuple>> {
                let names: Vec<&str> = Self::spec()
                    .fields
                    .iter()
                    .filter(|f| f.init && !f.kw_only)
                    .map(|f| f.name)
                    .collect();
                Ok(pyo3::types::PyTuple::new(py, names)?.unbind())
            }

            fn __repr__(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<String> {
                Self::refresh_owned(slf)?;
                Self::refresh_fields(slf)?;
                $crate::types::dataclass::repr_of(slf.py(), Self::spec(), &slf.borrow().values)
            }

            fn __richcmp__(
                slf: &pyo3::Bound<'_, Self>,
                other: &pyo3::Bound<'_, pyo3::PyAny>,
                op: pyo3::pyclass::CompareOp,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                let py = slf.py();
                if !matches!(op, pyo3::pyclass::CompareOp::Eq | pyo3::pyclass::CompareOp::Ne)
                    || !other.get_type().is(slf.get_type())
                {
                    return Ok(py.NotImplemented());
                }
                let Ok(other) = other.cast::<Self>() else {
                    return Ok(py.NotImplemented());
                };
                Self::refresh_owned(slf)?;
                Self::refresh_owned(other)?;
                Self::refresh_fields(slf)?;
                Self::refresh_fields(other)?;
                let mine = $crate::types::dataclass::compared(py, Self::spec(), &slf.borrow().values)?;
                let theirs = $crate::types::dataclass::compared(py, Self::spec(), &other.borrow().values)?;
                let equal = mine.eq(theirs)?;
                let answer = if matches!(op, pyo3::pyclass::CompareOp::Eq) { equal } else { !equal };
                Ok(pyo3::types::PyBool::new(py, answer).to_owned().into_any().unbind())
            }

            // Unhashable, as a dataclass with `eq` and without `frozen`.
            #[classattr]
            fn __hash__(py: pyo3::Python<'_>) -> pyo3::Py<pyo3::PyAny> {
                py.None()
            }

            /// The field values, the caller's objects. Not cleared: every
            /// field is always present (a getter reads it by position), so
            /// a cycle through the instance alone is broken by its
            /// `__dict__` or by another member's clear, as a tuple's is.
            fn __traverse__(
                &self,
                visit: pyo3::PyVisit<'_>,
            ) -> Result<(), pyo3::PyTraverseError> {
                $crate::gc::guarded(|| $crate::gc::Trace::trace(&self.values, &visit))
            }

            fn __reduce__<'py>(
                slf: &pyo3::Bound<'py, Self>,
            ) -> pyo3::PyResult<(pyo3::Bound<'py, pyo3::PyAny>, pyo3::Bound<'py, pyo3::types::PyTuple>)> {
                let py = slf.py();
                Self::refresh_owned(slf)?;
                Self::refresh_fields(slf)?;
                let args = pyo3::types::PyTuple::new(
                    py,
                    slf.borrow().values.iter().map(|v| v.bind(py)).collect::<Vec<_>>(),
                )?;
                Ok((slf.get_type().into_any(), args))
            }

            $(
                #[getter]
                fn $getter(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                    Self::refresh_owned(slf)?;
                    Ok(slf.borrow().values[$index].clone_ref(slf.py()))
                }

                #[setter]
                fn $setter(slf: &pyo3::Bound<'_, Self>, value: pyo3::Py<pyo3::PyAny>) -> pyo3::PyResult<()> {
                    Self::assign_owned(slf, $index, value)
                }
            )*

        }
    };
}

pub(crate) use mutable_dataclass;

/// What a class with a native handle (`(dict, native)`) holds beside its
/// fields: `refresh` writes it into the fields the way the fields' own
/// getters do, so `repr`, `==`, pickling and copying read what a getter
/// reads.
pub(crate) trait HeldFields: pyo3::PyClass {
    fn refresh(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<()>;
}

/// The field at `index` of a mutable dataclass's `values`.
pub(crate) fn field<'py>(
    values: &[pyo3::Py<pyo3::PyAny>],
    py: pyo3::Python<'py>,
    index: usize,
) -> pyo3::Bound<'py, pyo3::PyAny> {
    values[index].bind(py).clone()
}
