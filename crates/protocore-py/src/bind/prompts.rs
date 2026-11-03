// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.prompts` and `protocore.prompts.jinja_provider` as Python
//! names: the provider over `protocore::prompts`, the bundled registry, the
//! allowlisted loader and `bundled_prompt_provider`.
//!
//! The Python provider reads its templates from disk, as the reference does:
//! from `BUNDLED_TEMPLATE_DIR` (the package's `prompts/templates`) unless a
//! `template_dir` is given. Rendering is the crate's; this file converts the
//! context and raises what the reference raises — the contract's
//! `PromptTemplateNotFoundError` / `PromptTemplateRenderError`, the Python
//! exception a context object raised, or the Jinja2 / builtin exception the
//! reference lets through.

use std::collections::BTreeSet;
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::Arc;

use protocore::prompts::{
    BUNDLED_INCLUDE_ALLOWLIST, BUNDLED_TEMPLATES, JinjaPromptTemplateProvider, OrderedMap,
    PromptTemplateError, ProviderOptions, TemplateRoot, str_repr,
};
use pyo3::exceptions::{
    PyIndexError, PyKeyError, PyOverflowError, PyRuntimeError, PyTypeError, PyValueError,
    PyZeroDivisionError,
};
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyFrozenSet, PyModule, PyString, PyTuple};

use crate::surface::namespace;

mod host;

const PACKAGE_MODULE: &str = "protocore.prompts";
const MODULE: &str = "protocore.prompts.jinja_provider";
const CONTRACT_MODULE: &str = "protocore.contracts.prompts";

static NOT_FOUND: PyOnceLock<Py<PyAny>> = PyOnceLock::new();
static RENDER: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// The contract's exception class `name`, read on first use (the contract
/// module is the facade's and imports this extension).
fn contract_error<'py>(
    py: Python<'py>,
    cell: &'static PyOnceLock<Py<PyAny>>,
    name: &str,
) -> PyResult<Bound<'py, PyAny>> {
    let class = cell.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
        Ok(py.import(CONTRACT_MODULE)?.getattr(name)?.unbind())
    })?;
    Ok(class.bind(py).clone())
}

/// A module-level name of the facade module `module` when it is loaded (a
/// test may have replaced it, and the reference reads its globals at call
/// time), else `fallback`.
fn module_global<'py>(
    py: Python<'py>,
    module: &str,
    name: &str,
    fallback: impl FnOnce() -> PyResult<Bound<'py, PyAny>>,
) -> PyResult<Bound<'py, PyAny>> {
    let modules = py.import("sys")?.getattr("modules")?;
    if let Ok(found) = modules.get_item(module)
        && let Ok(value) = found.getattr(name)
    {
        return Ok(value);
    }
    fallback()
}

fn bundled_templates_proxy(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let dict = PyDict::new(py);
    for (name, file) in BUNDLED_TEMPLATES {
        dict.set_item(name, file)?;
    }
    py.import("types")?
        .getattr("MappingProxyType")?
        .call1((dict,))
}

fn bundled_template_dir(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    // `Path(str(resources.files("protocore.prompts") / "templates"))` of
    // the reference, from the package's own directory: this runs while the
    // package imports the extension, before `protocore.prompts` can load.
    let package = py
        .import("sys")?
        .getattr("modules")?
        .get_item("protocore")?;
    let root: String = package.getattr("__path__")?.get_item(0)?.extract()?;
    let path = py.import("pathlib")?.getattr("Path")?;
    path.call1((root,))?
        .call_method1("joinpath", ("prompts", "templates"))
}

fn raise(py: Python<'_>, err: PromptTemplateError) -> PyErr {
    if let Some(pending) = host::take_pending() {
        return pending;
    }
    let built = || -> PyResult<PyErr> {
        Ok(match err {
            PromptTemplateError::NotFound(message) => PyErr::from_value(
                contract_error(py, &NOT_FOUND, "PromptTemplateNotFoundError")?.call1((message,))?,
            ),
            PromptTemplateError::Render(message) => PyErr::from_value(
                contract_error(py, &RENDER, "PromptTemplateRenderError")?.call1((message,))?,
            ),
            PromptTemplateError::Unwrapped {
                class,
                message,
                lineno,
                filename,
            } => match class {
                "TypeError" => PyTypeError::new_err(message),
                "ValueError" => PyValueError::new_err(message),
                "OverflowError" => PyOverflowError::new_err(message),
                "ZeroDivisionError" => PyZeroDivisionError::new_err(message),
                "IndexError" => PyIndexError::new_err(message),
                "KeyError" => PyKeyError::new_err(message),
                "UnicodeDecodeError" => {
                    let class = py.import("builtins")?.getattr("UnicodeDecodeError")?;
                    let bytes = pyo3::types::PyBytes::new(py, b"\xff");
                    PyErr::from_value(class.call1(("utf-8", bytes, 0, 1, message))?)
                }
                jinja if jinja.starts_with("jinja2.exceptions.") => {
                    let name = &jinja["jinja2.exceptions.".len()..];
                    let class = py.import("jinja2.exceptions")?.getattr(name)?;
                    let exc = if matches!(
                        name,
                        "FilterArgumentError"
                            | "UndefinedError"
                            | "SecurityError"
                            | "TemplateNotFound"
                    ) {
                        class.call1((message,))?
                    } else {
                        let exc = class.call1((
                            message,
                            lineno.unwrap_or(1),
                            filename.clone(),
                            filename,
                        ))?;
                        // Jinja2 marks an error raised from a render as
                        // translated: `str()` is the message alone.
                        exc.setattr("translated", true)?;
                        exc
                    };
                    PyErr::from_value(exc)
                }
                _ => PyRuntimeError::new_err(message),
            },
        })
    };
    built().unwrap_or_else(|e| e)
}

/// Sandboxed prompt template provider: the reference's
/// `JinjaPromptTemplateProvider` over the crate's renderer.
#[pyclass(
    name = "JinjaPromptTemplateProvider",
    module = "protocore.prompts.jinja_provider",
    subclass,
    frozen
)]
pub(crate) struct PyJinjaPromptTemplateProvider {
    inner: Arc<JinjaPromptTemplateProvider>,
    template_dir: Py<PyAny>,
    registry: Py<PyAny>,
    /// The reference's `self._env`, built on first read.
    env: PyOnceLock<Py<PyAny>>,
}

/// The Python half of `_env` (`prompts/environment.py`).
const ENVIRONMENT_SOURCE: &str = include_str!("prompts/environment.py");

static ENVIRONMENT_MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

fn environment_module(py: Python<'_>) -> PyResult<Bound<'_, PyModule>> {
    let module = ENVIRONMENT_MODULE.get_or_try_init(py, || -> PyResult<Py<PyModule>> {
        let source =
            CString::new(ENVIRONMENT_SOURCE).map_err(|e| PyValueError::new_err(e.to_string()))?;
        let module = PyModule::from_code(
            py,
            &source,
            c"<protocore._rs: prompt environment>",
            c"protocore.prompts._native_environment",
        )?;
        // Nothing on disk holds it: like a module built into the extension,
        // it has no `__file__` (the name above is for tracebacks).
        module.delattr("__file__")?;
        Ok(module.unbind())
    })?;
    Ok(module.bind(py).clone())
}

/// What `_env.from_string` hands its templates: the provider's native
/// environment, checking and rendering a body's source.
#[pyclass(
    frozen,
    name = "_BodyRenderer",
    module = "protocore.prompts.jinja_provider"
)]
struct BodyRenderer {
    inner: Arc<JinjaPromptTemplateProvider>,
}

#[pymethods]
impl BodyRenderer {
    /// Compile `body`; Jinja2's `TemplateSyntaxError` when the engine cannot.
    fn check(&self, py: Python<'_>, body: &str) -> PyResult<()> {
        self.inner.check_body(body).map_err(|err| raise(py, err))
    }

    /// Render `body` with `context`, raising what Jinja2's render raises.
    fn render(&self, py: Python<'_>, body: &str, context: Bound<'_, PyDict>) -> PyResult<String> {
        let mut map = OrderedMap::new();
        for (key, value) in context.iter() {
            let Ok(key) = key.cast::<PyString>().map(|k| k.to_string()) else {
                return Err(PyTypeError::new_err("keywords must be strings"));
            };
            map.insert(key, host::to_value(&value)?);
        }
        host::clear_pending();
        let rendered = self.inner.render_body(body, Some(map));
        let rendered = rendered.map_err(|err| raise(py, err));
        host::clear_pending();
        rendered
    }
}

#[pymethods]
impl PyJinjaPromptTemplateProvider {
    #[new]
    #[pyo3(signature = (*, template_dir=None, registry=None, include_allowlist=None, inject_current_date=true))]
    fn new(
        py: Python<'_>,
        template_dir: Option<Bound<'_, PyAny>>,
        registry: Option<Bound<'_, PyAny>>,
        include_allowlist: Option<Bound<'_, PyAny>>,
        inject_current_date: bool,
    ) -> PyResult<Self> {
        // `template_dir or BUNDLED_TEMPLATE_DIR`
        let template_dir = match template_dir {
            Some(dir) if dir.is_truthy()? => dir,
            _ => module_global(py, MODULE, "BUNDLED_TEMPLATE_DIR", || {
                bundled_template_dir(py)
            })?,
        };
        // `MappingProxyType(dict(registry or BUNDLED_TEMPLATES))`
        let source = match registry {
            Some(registry) if registry.is_truthy()? => registry,
            _ => module_global(py, MODULE, "BUNDLED_TEMPLATES", || {
                bundled_templates_proxy(py)
            })?,
        };
        let dict = PyDict::new(py);
        dict.call_method1("update", (source,))?;
        let mut pairs = Vec::with_capacity(dict.len());
        for (name, file) in dict.iter() {
            pairs.push((name.extract::<String>()?, file.extract::<String>()?));
        }
        let registry = py
            .import("types")?
            .getattr("MappingProxyType")?
            .call1((dict,))?;
        let include_allowlist = match include_allowlist {
            Some(allow) if !allow.is_none() => {
                let mut set = BTreeSet::new();
                for item in allow.try_iter()? {
                    set.insert(item?.extract::<String>()?);
                }
                Some(set)
            }
            _ => None,
        };
        let dir: String = template_dir.str()?.extract()?;
        let inner = Arc::new(JinjaPromptTemplateProvider::new(ProviderOptions {
            root: TemplateRoot::Dir(PathBuf::from(dir)),
            registry: Some(pairs),
            include_allowlist,
            inject_current_date,
        }));
        Ok(Self {
            inner,
            template_dir: template_dir.unbind(),
            registry: registry.unbind(),
            env: PyOnceLock::new(),
        })
    }

    /// Render template `name` with `context`.
    #[pyo3(signature = (name, context=None))]
    fn render(
        &self,
        py: Python<'_>,
        name: Bound<'_, PyAny>,
        context: Option<Bound<'_, PyAny>>,
    ) -> PyResult<String> {
        let Ok(name) = name.cast::<PyString>().map(|n| n.to_string()) else {
            let keys = self.registry.bind(py).call_method0("keys")?;
            let sorted = py.import("builtins")?.getattr("sorted")?.call1((keys,))?;
            let message = format!(
                "unknown prompt template: {} — known: {}",
                name.repr()?,
                sorted.repr()?
            );
            return Err(raise(py, PromptTemplateError::NotFound(message)));
        };
        if !self.inner.registry().contains_key(&name) {
            return Err(raise(py, self.inner.render(&name, None).unwrap_err()));
        }
        // `dict(context or {})`
        let ctx = PyDict::new(py);
        if let Some(context) = context
            && context.is_truthy()?
        {
            ctx.call_method1("update", (context,))?;
        }
        let mut map = OrderedMap::new();
        for (key, value) in ctx.iter() {
            let Ok(key) = key.cast::<PyString>().map(|k| k.to_string()) else {
                return Err(PyTypeError::new_err("keywords must be strings"));
            };
            map.insert(key, host::to_value(&value)?);
        }
        host::clear_pending();
        let rendered = self.inner.render(&name, Some(map));
        let rendered = rendered.map_err(|err| raise(py, err));
        host::clear_pending();
        rendered
    }

    /// Return the canonical names this provider can render.
    #[getter]
    fn known_templates<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.known_templates())
    }

    #[getter(_template_dir)]
    fn template_dir(&self, py: Python<'_>) -> Py<PyAny> {
        self.template_dir.clone_ref(py)
    }

    #[getter(_registry)]
    fn registry(&self, py: Python<'_>) -> Py<PyAny> {
        self.registry.clone_ref(py)
    }

    #[getter(_inject_current_date)]
    fn inject_current_date(&self) -> bool {
        self.inner.inject_current_date()
    }

    /// The reference's `self._env`: a `SandboxedEnvironment` with the
    /// reference's options and an allowlisted loader over the same files,
    /// whose `from_string` renders in this provider's native environment
    /// (see `prompts/environment.py`).
    #[getter(_env)]
    fn env(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        let env = self.env.get_or_try_init(py, || -> PyResult<Py<PyAny>> {
            let loader = module_global(py, MODULE, "_AllowlistedFileSystemLoader", || {
                Ok(py.get_type::<PyAllowlistedLoader>().into_any())
            })?
            .call1((self.template_dir.bind(py),))?;
            let allowed: Vec<&str> = self
                .inner
                .include_allowlist()
                .iter()
                .map(String::as_str)
                .collect();
            loader.setattr("_allowed_for_include", PyFrozenSet::new(py, &allowed)?)?;
            let entries: Vec<&str> = self.inner.registry().values().map(String::as_str).collect();
            loader.setattr("_entry_point_names", PyFrozenSet::new(py, &entries)?)?;
            let renderer = Py::new(
                py,
                BodyRenderer {
                    inner: Arc::clone(&self.inner),
                },
            )?;
            Ok(environment_module(py)?
                .getattr("NativePromptEnvironment")?
                .call1((loader, renderer))?
                .unbind())
        })?;
        Ok(env.clone_ref(py))
    }
}

/// File-system loader that refuses to load names outside the allowlist: the
/// reference's `_AllowlistedFileSystemLoader.get_source`, over the same rules
/// as the provider's own loader.
#[pyclass(
    name = "_AllowlistedFileSystemLoader",
    module = "protocore.prompts.jinja_provider",
    subclass
)]
pub(crate) struct PyAllowlistedLoader {
    #[pyo3(get, set)]
    searchpath: Vec<String>,
    #[pyo3(get, set)]
    encoding: String,
    #[pyo3(get, set)]
    followlinks: bool,
    #[pyo3(get, set, name = "_allowed_for_include")]
    allowed_for_include: Py<PyAny>,
    #[pyo3(get, set, name = "_entry_point_names")]
    entry_point_names: Py<PyAny>,
}

#[pymethods]
impl PyAllowlistedLoader {
    #[new]
    fn new(py: Python<'_>, searchpath: Bound<'_, PyAny>) -> PyResult<Self> {
        let allowed: Vec<&str> = BUNDLED_INCLUDE_ALLOWLIST.to_vec();
        let entries: Vec<&str> = BUNDLED_TEMPLATES.iter().map(|(_, f)| *f).collect();
        let allowed = module_global(py, MODULE, "_BUNDLED_INCLUDE_ALLOWLIST", || {
            Ok(PyFrozenSet::new(py, &allowed)?.into_any())
        })?;
        Ok(Self {
            searchpath: vec![searchpath.str()?.extract()?],
            encoding: "utf-8".to_string(),
            followlinks: false,
            allowed_for_include: allowed.unbind(),
            entry_point_names: PyFrozenSet::new(py, &entries)?.into_any().unbind(),
        })
    }

    /// `(source, filename, uptodate)` of `template`, or `TemplateNotFound`.
    #[pyo3(signature = (environment, template))]
    fn get_source<'py>(
        &self,
        py: Python<'py>,
        environment: Bound<'py, PyAny>,
        template: String,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let _ = environment;
        let not_found = |message: Option<String>| -> PyResult<PyErr> {
            let class = py.import("jinja2")?.getattr("TemplateNotFound")?;
            let exc = match message {
                Some(message) => class.call1((template.as_str(), message))?,
                None => class.call1((template.as_str(),))?,
            };
            Ok(PyErr::from_value(exc))
        };
        let entry = self
            .entry_point_names
            .bind(py)
            .contains(template.as_str())?;
        if !entry
            && !self
                .allowed_for_include
                .bind(py)
                .contains(template.as_str())?
        {
            return Err(not_found(None)?);
        }
        let mut pieces = Vec::new();
        for piece in template.split('/') {
            if piece == ".." {
                return Err(not_found(None)?);
            }
            if !piece.is_empty() && piece != "." {
                pieces.push(piece);
            }
        }
        for root in &self.searchpath {
            let mut path = PathBuf::from(root);
            path.extend(&pieces);
            if !path.is_file() {
                continue;
            }
            let os_path = py.import("os.path")?;
            let filename = os_path.call_method1("normpath", (path.to_string_lossy().as_ref(),))?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("encoding", self.encoding.as_str())?;
            let contents = py
                .import("builtins")?
                .getattr("open")?
                .call((&filename,), Some(&kwargs))?;
            let text = contents.call_method0("read");
            contents.call_method0("close")?;
            let text = text?;
            let mtime = os_path.call_method1("getmtime", (&filename,))?;
            let uptodate = Bound::new(
                py,
                UpToDate {
                    filename: filename.clone().unbind(),
                    mtime: mtime.unbind(),
                },
            )?;
            return PyTuple::new(py, [text, filename, uptodate.into_any()]);
        }
        let paths: Vec<String> = self.searchpath.iter().map(|p| str_repr(p)).collect();
        let plural = if self.searchpath.len() == 1 {
            "path"
        } else {
            "paths"
        };
        Err(not_found(Some(format!(
            "{} not found in search {plural}: {}",
            str_repr(&template),
            paths.join(", ")
        )))?)
    }
}

/// The `uptodate` callable of a loaded source: the file's mtime unchanged.
#[pyclass(frozen)]
struct UpToDate {
    filename: Py<PyAny>,
    mtime: Py<PyAny>,
}

#[pymethods]
impl UpToDate {
    fn __call__(&self, py: Python<'_>) -> bool {
        py.import("os.path")
            .and_then(|p| p.call_method1("getmtime", (self.filename.bind(py),)))
            .and_then(|now| now.eq(self.mtime.bind(py)))
            .unwrap_or(false)
    }
}

/// The process-wide provider over the templates shipped in this package,
/// built on first use and kept in `protocore.prompts._BUNDLED`.
#[pyfunction]
fn bundled_prompt_provider(py: Python<'_>) -> PyResult<Bound<'_, PyAny>> {
    let package = py.import(PACKAGE_MODULE)?;
    let current = package.getattr("_BUNDLED")?;
    if !current.is_none() {
        return Ok(current);
    }
    let made = package.getattr("JinjaPromptTemplateProvider")?.call0()?;
    package.setattr("_BUNDLED", &made)?;
    Ok(made)
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let provider = py.get_type::<PyJinjaPromptTemplateProvider>();
    let loader = py.get_type::<PyAllowlistedLoader>();
    let entries: Vec<&str> = BUNDLED_INCLUDE_ALLOWLIST.to_vec();
    namespace::publish(m, MODULE, "JinjaPromptTemplateProvider", &provider)?;
    namespace::publish(m, MODULE, "_AllowlistedFileSystemLoader", &loader)?;
    namespace::publish(m, MODULE, "BUNDLED_TEMPLATES", bundled_templates_proxy(py)?)?;
    namespace::publish(m, MODULE, "BUNDLED_TEMPLATE_DIR", bundled_template_dir(py)?)?;
    namespace::publish(
        m,
        MODULE,
        "_BUNDLED_INCLUDE_ALLOWLIST",
        PyFrozenSet::new(py, &entries)?,
    )?;
    let function = wrap_pyfunction!(bundled_prompt_provider, m)?;
    function.setattr("__module__", PACKAGE_MODULE)?;
    namespace::publish(m, PACKAGE_MODULE, "bundled_prompt_provider", function)?;
    namespace::publish(m, PACKAGE_MODULE, "_BUNDLED", py.None())?;
    Ok(())
}
