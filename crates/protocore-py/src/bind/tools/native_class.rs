// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python classes with native methods, for the built-in tools.
//!
//! The reference's tools subclass `Tool`, an ABC the facade carries as the
//! pin writes it, and its pause signal subclasses `ToolError`. A pyclass
//! cannot have a Python base, so each such class is made the way a `class`
//! statement makes it: the base's metaclass called with the name, the bases
//! and a namespace — here a namespace of native callables. `isinstance(tool,
//! Tool)`, the ABC's abstract-method check and a host's Python subclass
//! (`super().__init__`, an overridden method the native code calls back
//! through the instance) all work as they do on the pin's class.
//!
//! The classes are made on first access to their name in the extension's
//! namespace (`publish_lazy`), when the facade module that imports them is
//! being executed and the base classes it imported first exist.

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple, PyType};

/// The body of a native method: the instance, then the call's other
/// positional and keyword arguments.
pub(crate) type MethodBody = for<'py> fn(
    &Bound<'py, PyAny>,
    &Bound<'py, PyTuple>,
    Option<&Bound<'py, PyDict>>,
) -> PyResult<Py<PyAny>>;

/// A method of a class made here: a descriptor whose bound form is
/// `types.MethodType(method, instance)`, as a function's is.
#[pyclass(frozen, name = "native_method", module = "protocore._rs")]
pub(crate) struct NativeMethod {
    name: &'static str,
    qualname: String,
    body: MethodBody,
}

#[pymethods]
impl NativeMethod {
    fn __get__(
        slf: Bound<'_, Self>,
        obj: Option<Bound<'_, PyAny>>,
        _owner: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        match obj {
            Some(obj) if !obj.is_none() => Ok(slf
                .py()
                .import("types")?
                .getattr("MethodType")?
                .call1((slf.clone(), obj))?
                .unbind()),
            _ => Ok(slf.into_any().unbind()),
        }
    }

    #[pyo3(signature = (*args, **kwargs))]
    fn __call__(
        &self,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let Ok(instance) = args.get_item(0) else {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "{}() missing 1 required positional argument: 'self'",
                self.qualname
            )));
        };
        let rest = args.get_slice(1, args.len());
        (self.body)(&instance, &rest, kwargs)
    }

    #[getter]
    fn __name__(&self) -> &'static str {
        self.name
    }

    #[getter]
    fn __qualname__(&self) -> &str {
        &self.qualname
    }

    fn __repr__(&self) -> String {
        format!("<native method {}>", self.qualname)
    }
}

/// The namespace of a class being made.
pub(crate) struct ClassBody<'py> {
    py: Python<'py>,
    name: &'static str,
    namespace: Bound<'py, PyDict>,
}

impl<'py> ClassBody<'py> {
    pub(crate) fn new(
        py: Python<'py>,
        module: &str,
        name: &'static str,
        doc: &str,
    ) -> PyResult<Self> {
        let namespace = PyDict::new(py);
        namespace.set_item("__module__", module)?;
        namespace.set_item("__qualname__", name)?;
        namespace.set_item("__doc__", doc)?;
        Ok(Self {
            py,
            name,
            namespace,
        })
    }

    /// A class attribute.
    pub(crate) fn attr(&self, name: &str, value: impl IntoPyObject<'py>) -> PyResult<&Self> {
        self.namespace.set_item(name, value)?;
        Ok(self)
    }

    fn method_object(&self, name: &'static str, body: MethodBody) -> PyResult<Py<NativeMethod>> {
        Py::new(
            self.py,
            NativeMethod {
                name,
                qualname: format!("{}.{name}", self.name),
                body,
            },
        )
    }

    /// A method.
    pub(crate) fn method(&self, name: &'static str, body: MethodBody) -> PyResult<&Self> {
        let method = self.method_object(name, body)?;
        self.namespace.set_item(name, method)?;
        Ok(self)
    }

    /// A read-only property.
    pub(crate) fn property(&self, name: &'static str, getter: MethodBody) -> PyResult<&Self> {
        let getter = self.method_object(name, getter)?;
        let property = self
            .py
            .import("builtins")?
            .getattr("property")?
            .call1((getter,))?;
        self.namespace.set_item(name, property)?;
        Ok(self)
    }

    /// The class, made by the metaclass of the first base.
    pub(crate) fn build(self, bases: &[Bound<'py, PyAny>]) -> PyResult<Bound<'py, PyType>> {
        let bases = PyTuple::new(self.py, bases)?;
        let meta = match bases.get_item(0) {
            Ok(first) => first.get_type().into_any(),
            Err(_) => self.py.get_type::<PyType>().into_any(),
        };
        Ok(meta
            .call1((self.name, bases, self.namespace))?
            .cast_into::<PyType>()?)
    }
}

/// The argument `name` of a call: positional at `index`, or by keyword.
pub(crate) fn argument<'py>(
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
    index: usize,
    name: &str,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    if index < args.len() {
        return Ok(Some(args.get_item(index)?));
    }
    match kwargs {
        Some(kwargs) => kwargs.get_item(name),
        None => Ok(None),
    }
}

/// [`argument`], required.
pub(crate) fn required<'py>(
    args: &Bound<'py, PyTuple>,
    kwargs: Option<&Bound<'py, PyDict>>,
    index: usize,
    name: &str,
    qualname: &str,
) -> PyResult<Bound<'py, PyAny>> {
    argument(args, kwargs, index, name)?.ok_or_else(|| {
        pyo3::exceptions::PyTypeError::new_err(format!(
            "{qualname}() missing 1 required positional argument: '{name}'"
        ))
    })
}
