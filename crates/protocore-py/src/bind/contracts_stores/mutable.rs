// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A mutable, slotted dataclass of the pin as a native class: what
//! `native_dataclass!` does for a frozen one, over fields that take
//! assignment.
//!
//! The dataclass `__init__` over the catalog's fields and defaults, field
//! reads and writes, equality over the compare fields, no hash (a dataclass
//! with `eq=True` and no `frozen` is unhashable), the dataclass `repr`,
//! `__match_args__`, pickling and copying by field. `dataclasses` sees the
//! class through the declarations the types area adds to every class the
//! catalog names as a dataclass. An attribute that is no field is refused as
//! a slotted class refuses it (`AttributeError`), unless the class is
//! subclassed in Python, whose instances carry a dictionary.
//!
//! It lives here, beside its one user, because the model base has only the
//! frozen kind; it uses the base's own helpers (`bind_init`, `compared`,
//! `repr_of`) and changes none of them.

macro_rules! mutable_dataclass {
    ($pystruct:ident, $pyname:literal, $module:literal) => {
        #[pyo3::pyclass(subclass, name = $pyname, module = $module)]
        pub(crate) struct $pystruct {
            /// By the pin's field order; `None` for a field that was deleted.
            values: Vec<Option<pyo3::Py<pyo3::PyAny>>>,
        }

        impl $pystruct {
            fn spec() -> &'static $crate::types::dataclass::DataclassSpec {
                $crate::types::dataclass::spec($module, $pyname).expect(concat!(
                    "the catalog declares ",
                    $module,
                    ".",
                    $pyname
                ))
            }

            fn live(
                &self,
                py: pyo3::Python<'_>,
            ) -> pyo3::PyResult<Vec<pyo3::Py<pyo3::PyAny>>> {
                self.values
                    .iter()
                    .zip(Self::spec().fields)
                    .map(|(value, field)| match value {
                        Some(value) => Ok(value.clone_ref(py)),
                        None => Err(pyo3::exceptions::PyAttributeError::new_err(field.name)),
                    })
                    .collect()
            }

            /// The hooks an owner of instances installed, if any
            /// ([`Hooks`](crate::bind::contracts_stores::mutable::Hooks)).
            #[allow(dead_code, reason = "a class whose owner installs no hooks")]
            pub(crate) fn hooks(
            ) -> &'static std::sync::OnceLock<$crate::bind::contracts_stores::mutable::Hooks> {
                static HOOKS: std::sync::OnceLock<$crate::bind::contracts_stores::mutable::Hooks> =
                    std::sync::OnceLock::new();
                &HOOKS
            }

            /// Take in the values the hooks say the fields hold now.
            fn refresh(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<()> {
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
                            replaced.push(this.values[index].replace(value));
                        }
                    }
                }
                drop(replaced);
                Ok(())
            }

            /// Tell the hooks the fields were written.
            fn written(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<()> {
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
                        .map(|(f, v)| (f.name, v.as_ref().map(|v| v.clone_ref(py))))
                        .collect()
                };
                (hooks.written)(slf.as_any(), &values)
            }

            fn field_value(
                &self,
                py: pyo3::Python<'_>,
                name: &str,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                match Self::spec().fields.iter().position(|f| f.name == name) {
                    Some(index) => match &self.values[index] {
                        Some(value) => Ok(value.clone_ref(py)),
                        None => Err(pyo3::exceptions::PyAttributeError::new_err(name.to_string())),
                    },
                    None => Err(pyo3::exceptions::PyAttributeError::new_err(format!(
                        "'{}' object has no attribute '{name}'",
                        $pyname
                    ))),
                }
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
                let values = $crate::types::dataclass::bind_init(py, Self::spec(), args, kwargs)?;
                Ok(Self {
                    values: values.into_iter().map(Some).collect(),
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

            /// The value of a field, or the error a missing attribute is.
            fn _protocore_field(
                slf: &pyo3::Bound<'_, Self>,
                name: &str,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                Self::__getattr__(slf, name)
            }

            /// The same read for the field descriptors `types::dataclass`
            /// puts on the class (`IntentRecord.state` is the slot's
            /// descriptor, as on the pin's `slots=True` dataclass).
            fn __protocore_field__(
                slf: &pyo3::Bound<'_, Self>,
                name: &str,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                Self::__getattr__(slf, name)
            }

            fn __getattr__(
                slf: &pyo3::Bound<'_, Self>,
                name: &str,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                Self::refresh(slf)?;
                slf.borrow().field_value(slf.py(), name)
            }

            fn __setattr__(
                slf: &pyo3::Bound<'_, Self>,
                name: &str,
                value: pyo3::Bound<'_, pyo3::PyAny>,
            ) -> pyo3::PyResult<()> {
                match Self::spec().fields.iter().position(|f| f.name == name) {
                    Some(index) => {
                        Self::refresh(slf)?;
                        slf.borrow_mut().values[index] = Some(value.unbind());
                        Self::written(slf)
                    }
                    None => $crate::bind::contracts_stores::mutable::other_attr(
                        slf.as_any(),
                        slf.get_type().is(&slf.py().get_type::<Self>()),
                        $pyname,
                        name,
                        Some(value),
                    ),
                }
            }

            fn __delattr__(slf: &pyo3::Bound<'_, Self>, name: &str) -> pyo3::PyResult<()> {
                match Self::spec().fields.iter().position(|f| f.name == name) {
                    Some(index) => {
                        Self::refresh(slf)?;
                        let taken = slf.borrow_mut().values[index].take();
                        match taken {
                            Some(_) => Self::written(slf),
                            None => Err(pyo3::exceptions::PyAttributeError::new_err(
                                name.to_string(),
                            )),
                        }
                    }
                    None => $crate::bind::contracts_stores::mutable::other_attr(
                        slf.as_any(),
                        slf.get_type().is(&slf.py().get_type::<Self>()),
                        $pyname,
                        name,
                        None,
                    ),
                }
            }

            /// A slotted dataclass that is not frozen defines no state of its
            /// own, so protocols 0 and 1 refuse it as Python's do.
            fn __reduce_ex__<'py>(
                slf: &pyo3::Bound<'py, Self>,
                protocol: i64,
            ) -> pyo3::PyResult<(
                pyo3::Bound<'py, pyo3::PyAny>,
                pyo3::Bound<'py, pyo3::types::PyTuple>,
            )> {
                if protocol < 2 {
                    return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                        "a class that defines __slots__ without defining __getstate__ cannot be pickled with protocol {protocol}"
                    )));
                }
                Self::__reduce__(slf)
            }

            fn __reduce__<'py>(
                slf: &pyo3::Bound<'py, Self>,
            ) -> pyo3::PyResult<(
                pyo3::Bound<'py, pyo3::PyAny>,
                pyo3::Bound<'py, pyo3::types::PyTuple>,
            )> {
                let py = slf.py();
                let spec = Self::spec();
                Self::refresh(slf)?;
                let values = slf.borrow().live(py)?;
                let args = pyo3::types::PyTuple::new(
                    py,
                    spec.fields
                        .iter()
                        .zip(&values)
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
                Self::refresh(slf)?;
                Self::refresh(&other)?;
                let mine = $crate::types::dataclass::compared(py, spec, &slf.borrow().live(py)?)?;
                let theirs =
                    $crate::types::dataclass::compared(py, spec, &other.borrow().live(py)?)?;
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

            fn __repr__(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<String> {
                Self::refresh(slf)?;
                $crate::types::dataclass::repr_of(slf.py(), Self::spec(), &slf.borrow().live(slf.py())?)
            }

            fn __traverse__(
                &self,
                visit: pyo3::PyVisit<'_>,
            ) -> Result<(), pyo3::PyTraverseError> {
                $crate::gc::guarded(|| {
                    for value in self.values.iter().flatten() {
                        visit.call(value)?;
                    }
                    Ok(())
                })
            }

            fn __clear__(&mut self) {
                self.values.iter_mut().for_each(|value| *value = None);
            }
        }
    };
}

pub(crate) use mutable_dataclass;

use pyo3::prelude::*;

/// What an owner of a class's instances is told, and asked, about an
/// instance whose fields it keeps somewhere else as well as on the instance
/// (an engine's state that hands its records out as these objects). Without
/// hooks an instance is what it holds; with them every read of a field (and
/// `==`, `repr`, pickling) first takes in what `refresh` answers, and every
/// assignment or deletion of a field is told to `written` with the values the
/// fields hold then.
/// What `Hooks::refresh` answers: the fields' values by name, or nothing.
pub(crate) type Refreshed = PyResult<Option<Vec<(String, Py<PyAny>)>>>;
/// The fields' values by name as `Hooks::written` is told them.
pub(crate) type FieldValues<'a> = &'a [(&'static str, Option<Py<PyAny>>)];

pub(crate) struct Hooks {
    /// The values, by field name, the instance's fields hold now, or `None`
    /// when the owner keeps nothing for it.
    pub(crate) refresh: fn(&Bound<'_, PyAny>) -> Refreshed,
    /// The instance's fields were written: what each holds now (`None` for
    /// a deleted one).
    pub(crate) written: fn(&Bound<'_, PyAny>, FieldValues<'_>) -> PyResult<()>,
}

/// What assigning to, or deleting, a name that is no field does: an instance of
/// a Python subclass has a dictionary and takes it there; an instance of the
/// class itself has no place for it (`__slots__`), and a property refuses as a
/// property does.
pub(crate) fn other_attr(
    instance: &Bound<'_, PyAny>,
    exact: bool,
    class: &str,
    name: &str,
    value: Option<Bound<'_, PyAny>>,
) -> PyResult<()> {
    if !exact && let Ok(dict) = instance.getattr("__dict__") {
        return match value {
            Some(value) => dict.set_item(name, value),
            None => dict
                .del_item(name)
                .map_err(|_| pyo3::exceptions::PyAttributeError::new_err(name.to_string())),
        };
    }
    let is_property = instance
        .get_type()
        .getattr(name)
        .and_then(|attr| {
            attr.get_type()
                .name()
                .map(|n| n == "getset_descriptor" || n == "property")
        })
        .unwrap_or(false);
    if !is_property {
        return Err(crate::types::interpreter::slots_setattr_error(
            instance.py(),
            class,
            name,
            value.is_none(),
        ));
    }
    let what = if value.is_some() { "setter" } else { "deleter" };
    Err(pyo3::exceptions::PyAttributeError::new_err(format!(
        "property '{name}' of '{class}' object has no {what}"
    )))
}

/// A property for each field on the class, so a field is found where Python
/// looks for one without reading an instance (`inspect.getattr_static`, which a
/// `runtime_checkable` Protocol of properties asks, and `hasattr` on the
/// class). The read is the instance's own; assignment and deletion are the
/// class's `__setattr__` and `__delattr__`, which never reach a property.
pub(crate) fn install_fields(
    cls: &Bound<'_, pyo3::types::PyType>,
    names: &[&'static str],
) -> PyResult<()> {
    let py = cls.py();
    let property = py.import("builtins")?.getattr("property")?;
    for name in names {
        let key = *name;
        let getter = pyo3::types::PyCFunction::new_closure(
            py,
            None,
            None,
            move |args: &Bound<'_, pyo3::types::PyTuple>,
                  _kwargs: Option<&Bound<'_, pyo3::types::PyDict>>|
                  -> PyResult<Py<PyAny>> {
                let instance = args.get_item(0)?;
                Ok(instance
                    .get_type()
                    .getattr("_protocore_field")?
                    .call1((&instance, key))?
                    .unbind())
            },
        )?;
        cls.setattr(key, property.call1((getter,))?)?;
    }
    Ok(())
}
