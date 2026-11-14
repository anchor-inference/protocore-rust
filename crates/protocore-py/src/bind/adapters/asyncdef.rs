// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Native methods that `inspect` reads as `async def`.
//!
//! The reference's adapters declare their contract methods with `async def`,
//! and the conformance suites check exactly that: `inspect.iscoroutinefunction`
//! and `inspect.isasyncgenfunction` of the bound method, and
//! `inspect.signature` for the parameters the core passes by keyword. A
//! `#[pymethods]` method is a builtin, which answers `False` to both.
//!
//! [`AsyncMethod`] is a descriptor put on the class in its place. Its bound
//! form ([`BoundAsyncMethod`]) is function-like to `inspect`: it has a
//! `__code__` whose flags say coroutine or async generator, `__defaults__`,
//! `__kwdefaults__`, `__annotations__` and a `__signature__`. The code object
//! is compiled from a one-line declaration of the method's parameters and is
//! never run; a call goes to the native body, which gets the arguments bound
//! by that signature (`Signature.bind` plus defaults, so a wrong call raises
//! the `TypeError` a Python method raises).

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyTuple, PyType};

/// What a call of the method returns: a coroutine or an async iterator.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kind {
    Coroutine,
    AsyncGenerator,
}

/// The native body: the instance and the bound arguments (name to value,
/// defaults applied, `self` left out).
pub(crate) type Body = fn(&Bound<'_, PyAny>, &Bound<'_, PyDict>) -> PyResult<Py<PyAny>>;

/// An `async def` of a native class.
#[pyclass(module = "protocore._rs", name = "async_method", frozen)]
pub(crate) struct AsyncMethod {
    name: String,
    qualname: String,
    code: Py<PyAny>,
    defaults: Py<PyAny>,
    kwdefaults: Py<PyAny>,
    signature: Py<PyAny>,
    bound_signature: Py<PyAny>,
    body: Body,
}

crate::gc::gc_class!(AsyncMethod {
    traverse: [code, defaults, kwdefaults, signature, bound_signature]
});

/// The stub a declaration compiles to: `async def name(params): ...`.
fn stub<'py>(py: Python<'py>, name: &str, params: &str, kind: Kind) -> PyResult<Bound<'py, PyAny>> {
    let body = match kind {
        Kind::Coroutine => "pass",
        Kind::AsyncGenerator => "yield",
    };
    let source = format!("async def {name}({params}):\n    {body}\n");
    let namespace = PyDict::new(py);
    let builtins = py.import("builtins")?;
    let code = builtins.call_method1("compile", (source, "<native>", "exec"))?;
    builtins.call_method1("exec", (code, &namespace))?;
    namespace
        .get_item(name)?
        .ok_or_else(|| pyo3::exceptions::PyRuntimeError::new_err("stub not compiled"))
}

impl AsyncMethod {
    /// Put `async def name(params)` with the native `body` on `class`.
    /// `params` is the parameter list as Python writes it, `self` first.
    pub(crate) fn install(
        class: &Bound<'_, PyType>,
        name: &str,
        params: &str,
        kind: Kind,
        body: Body,
    ) -> PyResult<()> {
        let py = class.py();
        let function = stub(py, name, params, kind)?;
        let qualname = format!("{}.{name}", class.qualname()?);
        let signature = py
            .import("inspect")?
            .call_method1("signature", (&function,))?;
        let parameters: Vec<Bound<'_, PyAny>> = signature
            .getattr("parameters")?
            .call_method0("values")?
            .try_iter()?
            .collect::<PyResult<_>>()?;
        let kwargs = PyDict::new(py);
        kwargs.set_item("parameters", parameters.get(1..).unwrap_or(&[]).to_vec())?;
        let bound_signature = signature.call_method("replace", (), Some(&kwargs))?;
        let method = AsyncMethod {
            name: name.to_owned(),
            qualname,
            code: function.getattr("__code__")?.unbind(),
            defaults: function.getattr("__defaults__")?.unbind(),
            kwdefaults: function.getattr("__kwdefaults__")?.unbind(),
            signature: signature.unbind(),
            bound_signature: bound_signature.unbind(),
            body,
        };
        class.setattr(name, Py::new(py, method)?)
    }

    fn invoke(
        &self,
        instance: &Bound<'_, PyAny>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let bound = self
            .bound_signature
            .bind(instance.py())
            .call_method("bind", args, kwargs)?;
        bound.call_method0("apply_defaults")?;
        let arguments = PyDict::new(instance.py());
        arguments.update(
            bound
                .getattr("arguments")?
                .cast::<pyo3::types::PyMapping>()?,
        )?;
        (self.body)(instance, &arguments)
    }
}

#[pymethods]
impl AsyncMethod {
    fn __get__(
        slf: Bound<'_, Self>,
        obj: Option<Bound<'_, PyAny>>,
        _owner: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        match obj {
            Some(obj) if !obj.is_none() => Ok(Py::new(
                slf.py(),
                BoundAsyncMethod {
                    method: slf.clone().unbind(),
                    instance: obj.unbind(),
                },
            )?
            .into_any()),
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
        self.invoke(&instance, &rest, kwargs)
    }

    #[getter]
    fn __name__(&self) -> &str {
        &self.name
    }

    #[getter]
    fn __qualname__(&self) -> &str {
        &self.qualname
    }

    #[getter]
    fn __code__(&self, py: Python<'_>) -> Py<PyAny> {
        self.code.clone_ref(py)
    }

    #[getter]
    fn __defaults__(&self, py: Python<'_>) -> Py<PyAny> {
        self.defaults.clone_ref(py)
    }

    #[getter]
    fn __kwdefaults__(&self, py: Python<'_>) -> Py<PyAny> {
        self.kwdefaults.clone_ref(py)
    }

    #[getter]
    fn __annotations__<'py>(&self, py: Python<'py>) -> Bound<'py, PyDict> {
        PyDict::new(py)
    }

    #[getter]
    fn __signature__(&self, py: Python<'_>) -> Py<PyAny> {
        self.signature.clone_ref(py)
    }

    fn __repr__(&self) -> String {
        format!("<native async function {}>", self.qualname)
    }
}

/// [`AsyncMethod`] bound to an instance.
#[pyclass(module = "protocore._rs", name = "bound_async_method", frozen)]
pub(crate) struct BoundAsyncMethod {
    method: Py<AsyncMethod>,
    instance: Py<PyAny>,
}

crate::gc::gc_class!(BoundAsyncMethod {
    traverse: [method, instance]
});

#[pymethods]
impl BoundAsyncMethod {
    #[pyo3(signature = (*args, **kwargs))]
    fn __call__(
        &self,
        py: Python<'_>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        self.method
            .get()
            .invoke(self.instance.bind(py), args, kwargs)
    }

    #[getter]
    fn __self__(&self, py: Python<'_>) -> Py<PyAny> {
        self.instance.clone_ref(py)
    }

    #[getter]
    fn __func__(&self, py: Python<'_>) -> Py<AsyncMethod> {
        self.method.clone_ref(py)
    }

    #[getter]
    fn __name__(&self) -> &str {
        &self.method.get().name
    }

    #[getter]
    fn __qualname__(&self) -> &str {
        &self.method.get().qualname
    }

    #[getter]
    fn __code__(&self, py: Python<'_>) -> Py<PyAny> {
        self.method.get().code.clone_ref(py)
    }

    #[getter]
    fn __defaults__(&self, py: Python<'_>) -> Py<PyAny> {
        self.method.get().defaults.clone_ref(py)
    }

    #[getter]
    fn __kwdefaults__(&self, py: Python<'_>) -> Py<PyAny> {
        self.method.get().kwdefaults.clone_ref(py)
    }

    #[getter]
    fn __annotations__<'py>(&self, py: Python<'py>) -> Bound<'py, PyDict> {
        PyDict::new(py)
    }

    #[getter]
    fn __signature__(&self, py: Python<'_>) -> Py<PyAny> {
        self.method.get().bound_signature.clone_ref(py)
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> bool {
        other.cast::<BoundAsyncMethod>().is_ok_and(|other| {
            let other = other.get();
            other.method.is(&self.method) && other.instance.bind(py).is(self.instance.bind(py))
        })
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        let pair = (
            self.method.as_ptr() as usize,
            self.instance.bind(py).hash()?,
        );
        PyTuple::new(
            py,
            [
                pair.0.into_pyobject(py)?.into_any(),
                pair.1.into_pyobject(py)?.into_any(),
            ],
        )?
        .hash()
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!(
            "<bound method {} of {}>",
            self.method.get().qualname,
            self.instance.bind(py).repr()?
        ))
    }
}
