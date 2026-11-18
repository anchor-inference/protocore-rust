// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A frozen dataclass of the pin as a native class a host can subclass.
//!
//! `native_dataclass!` binds the fields in `__new__`, so a subclass whose
//! `__init__` takes other arguments cannot be made. The pin's dataclass is
//! made by `object.__new__` and bound by its generated `__init__`; this class
//! is made the same way: `__new__` takes any arguments and binds nothing, and
//! `__init__` (the dataclass `__init__` over the catalog's fields, which a
//! subclass reaches with `super().__init__(...)`) binds them once. A field
//! read before `__init__` ran is the `AttributeError` of an unset field.
//!
//! Assignment follows the pin's frozen `__setattr__`: on an instance of the
//! class itself any name, and on a subclass's a field, is refused with
//! `FrozenInstanceError`; any other name goes to `object.__setattr__`. The
//! two methods are Python functions put on the class ([`install`]) rather
//! than native slots: `object.__setattr__` refuses an instance whose type's
//! nearest native `__setattr__` is not its own, so with a native slot a
//! subclass could never set an attribute of its own, which the pin's can. Equality, hashing, the
//! dataclass `repr`, `__match_args__` and pickling are `native_dataclass!`'s.
//! A second `__init__` of a bound instance is refused with the
//! `FrozenInstanceError` of its first field (the pin's rebinds the fields).

/// `native_open_dataclass!(PyName, "Name", "module")`, optionally followed by
/// `weakref` for a class without slots (the pin's instance takes weak
/// references then).
#[macro_export]
macro_rules! native_open_dataclass {
    ($pystruct:ident, $pyname:literal, $module:literal $(, $extra:ident)*) => {
        #[pyo3::pyclass(frozen, subclass, $($extra,)* name = $pyname, module = $module)]
        pub(crate) struct $pystruct {
            pub(crate) cell: std::sync::OnceLock<Vec<pyo3::Py<pyo3::PyAny>>>,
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

            /// An instance bound to `values`, in field order.
            #[allow(dead_code)]
            pub(crate) fn of(values: Vec<pyo3::Py<pyo3::PyAny>>) -> Self {
                let cell = std::sync::OnceLock::new();
                let _ = cell.set(values);
                Self { cell }
            }

            /// The values, or the error of a field read before `__init__`.
            fn bound(&self, name: &str) -> pyo3::PyResult<&[pyo3::Py<pyo3::PyAny>]> {
                self.cell.get().map(Vec::as_slice).ok_or_else(|| {
                    pyo3::exceptions::PyAttributeError::new_err(format!(
                        "'{}' object has no attribute '{name}'",
                        $pyname
                    ))
                })
            }

            fn first_bound(&self) -> pyo3::PyResult<&[pyo3::Py<pyo3::PyAny>]> {
                let first = Self::spec().fields.first().map_or("", |f| f.name);
                self.bound(first)
            }
        }

        #[pyo3::pymethods]
        impl $pystruct {
            #[new]
            #[pyo3(signature = (*args, **kwargs))]
            fn __new__(
                args: &pyo3::Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>,
            ) -> Self {
                let _ = (args, kwargs);
                Self {
                    cell: std::sync::OnceLock::new(),
                }
            }

            #[pyo3(signature = (*args, **kwargs))]
            fn __init__(
                slf: &pyo3::Bound<'_, Self>,
                args: &pyo3::Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>,
            ) -> pyo3::PyResult<()> {
                let py = slf.py();
                let spec = Self::spec();
                let values = $crate::types::dataclass::bind_init(py, spec, args, kwargs)?;
                slf.get().cell.set(values).map_err(|_| {
                    $crate::types::dataclass::frozen_error(
                        py,
                        spec,
                        spec.fields.first().map_or("", |f| f.name),
                        false,
                    )
                })
            }

            #[classattr]
            fn __match_args__(
                py: pyo3::Python<'_>,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::types::PyTuple>> {
                Ok(pyo3::types::PyTuple::new(
                    py,
                    Self::spec()
                        .fields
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
                    Some(index) => Ok(self.bound(name)?[index].clone_ref(py)),
                    None => Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                        "'{}' object has no attribute '{name}'",
                        $pyname
                    ))),
                }
            }

            fn __reduce__<'py>(
                slf: &pyo3::Bound<'py, Self>,
            ) -> pyo3::PyResult<(
                pyo3::Bound<'py, pyo3::PyAny>,
                pyo3::Bound<'py, pyo3::types::PyTuple>,
            )> {
                let py = slf.py();
                let spec = Self::spec();
                let values = slf.get().first_bound()?;
                let args = pyo3::types::PyTuple::new(
                    py,
                    spec.fields
                        .iter()
                        .zip(values)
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
                let mine = $crate::types::dataclass::compared(py, spec, slf.get().first_bound()?)?;
                let theirs =
                    $crate::types::dataclass::compared(py, spec, other.get().first_bound()?)?;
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
                $crate::types::dataclass::compared(py, Self::spec(), self.first_bound()?)?.hash()
            }

            fn __repr__(&self, py: pyo3::Python<'_>) -> pyo3::PyResult<String> {
                $crate::types::dataclass::repr_of(py, Self::spec(), self.first_bound()?)
            }

            fn __traverse__(
                &self,
                visit: pyo3::PyVisit<'_>,
            ) -> Result<(), pyo3::PyTraverseError> {
                $crate::gc::guarded(|| $crate::gc::Trace::trace(&self.cell, &visit))
            }
        }
    };
}

use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::PyType;

use super::{frozen_error, spec};

const CODE: &std::ffi::CStr = c"def install(cls, assign):
    def __setattr__(self, name, value):
        assign(cls, self, name, value, False)

    def __delattr__(self, name):
        assign(cls, self, name, None, True)

    for method in (__setattr__, __delattr__):
        method.__qualname__ = cls.__qualname__ + '.' + method.__name__
        method.__module__ = cls.__module__
    cls.__setattr__ = __setattr__
    cls.__delattr__ = __delattr__
";

/// The pin's frozen `__setattr__` / `__delattr__` (`delete`) of the class
/// `cls` on `obj`, an instance of it or of a subclass.
#[pyfunction]
fn assign(
    cls: &Bound<'_, PyType>,
    obj: &Bound<'_, PyAny>,
    name: &str,
    value: Bound<'_, PyAny>,
    delete: bool,
) -> PyResult<()> {
    let py = obj.py();
    let module: String = cls.getattr("__module__")?.extract()?;
    let class_name: String = cls.getattr("__name__")?.extract()?;
    let spec = spec(&module, &class_name).ok_or_else(|| {
        pyo3::exceptions::PyTypeError::new_err(format!("{class_name} is not a dataclass"))
    })?;
    let is_field = spec.fields.iter().any(|f| f.name == name);
    if is_field || obj.get_type().is(cls) {
        return Err(frozen_error(py, spec, name, delete));
    }
    // `super(cls, self).__setattr__(name, value)`.
    let object = py.get_type::<PyAny>();
    if delete {
        object.getattr("__delattr__")?.call1((obj, name))?;
    } else {
        object.getattr("__setattr__")?.call1((obj, name, value))?;
    }
    Ok(())
}

/// Put the frozen `__setattr__` and `__delattr__` on a class of
/// `native_open_dataclass!`.
pub(crate) fn install(class: &Bound<'_, PyType>) -> PyResult<()> {
    static INSTALL: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
    let py = class.py();
    let installer = INSTALL.get_or_try_init(py, || -> PyResult<_> {
        // Run in a namespace of its own rather than as a module: nothing is
        // added to `sys.modules`, so no module claims a file it is not.
        let globals = pyo3::types::PyDict::new(py);
        globals.set_item("__builtins__", py.import("builtins")?)?;
        py.run(CODE, Some(&globals), None)?;
        Ok(globals
            .get_item("install")?
            .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("install is not defined"))?
            .unbind())
    })?;
    installer
        .bind(py)
        .call1((class, wrap_pyfunction!(assign, py)?))?;
    Ok(())
}
