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

/// What a render gives the caller. An exception a Python object of the
/// context raised escapes the render, as in the reference, even where the
/// engine went on (it keeps the value of a failed attribute lookup until it
/// is used, and a comparison does not use it).
fn finish(py: Python<'_>, rendered: Result<String, PromptTemplateError>) -> PyResult<String> {
    match rendered {
        Ok(text) => match host::take_pending() {
            Some(pending) => Err(pending),
            None => Ok(text),
        },
        Err(err) => Err(raise(py, err)),
    }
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

/// Whether the host changed the provider's `_env` (`customised()` of
/// `prompts/environment.py`), read without running Python code.
fn customised(env: &Bound<'_, PyAny>) -> PyResult<bool> {
    let py = env.py();
    if env
        .getattr(pyo3::intern!(py, "_native_customised"))?
        .is_truthy()?
    {
        return Ok(true);
    }
    let loader = env.getattr(pyo3::intern!(py, "_native_loader"))?;
    Ok(match loader.cast::<PyAllowlistedLoader>() {
        Ok(own) => own.borrow().changed,
        Err(_) => env.call_method0("customised")?.is_truthy()?,
    })
}

/// Readings of a provider's templates (`context_uses` of
/// `prompts/environment.py`), by what was read (a template file, or the
/// source of a body) and the context names read for, with the loader's
/// up-to-date checks of every file the reading read. Kept in a Python dict
/// (reached under the GIL) on the provider: what a reading sees depends on
/// the provider's loader.
#[pyclass(frozen, name = "_Reading", module = "protocore.prompts.jinja_provider")]
struct Reading {
    table: Arc<host::UseTable>,
    uptodate: Vec<Py<PyAny>>,
}

crate::gc::gc_class!(Reading {
    traverse: [uptodate]
});

/// Readings a provider keeps before it forgets them all.
const READINGS_LIMIT: usize = 256;

/// The reading of `what` (a file name, with `source` its text, or a body)
/// for the context names `names`: from `cache` while every file it read is
/// up to date, else read again and kept. `source` gives the text and the
/// up-to-date check of the template itself (`None` for a body, which is
/// read from `body`).
fn reading<'py>(
    py: Python<'py>,
    cache: &Bound<'py, PyDict>,
    env: &Bound<'py, PyAny>,
    key: (&str, &str),
    names: &[String],
    source: impl FnOnce() -> PyResult<Option<(Bound<'py, PyAny>, Option<Bound<'py, PyAny>>)>>,
) -> PyResult<Arc<host::UseTable>> {
    let cache_key = PyTuple::new(
        py,
        [
            PyString::new(py, key.0).into_any(),
            PyString::new(py, key.1).into_any(),
            PyTuple::new(py, names)?.into_any(),
        ],
    )?;
    if let Some(found) = cache.get_item(&cache_key)? {
        let found = found.cast_into::<Reading>()?;
        let found = found.get();
        let mut fresh = true;
        for check in &found.uptodate {
            let check = check.bind(py);
            let current = match check.cast::<UpToDate>() {
                Ok(own) => own.get().fresh(),
                Err(_) => check.call0()?.is_truthy()?,
            };
            if !current {
                fresh = false;
                break;
            }
        }
        if fresh {
            return Ok(Arc::clone(&found.table));
        }
    }
    let (text, own) = match source()? {
        Some(found) => found,
        // The template cannot be read; the render reports it.
        None => return Ok(Arc::new(host::UseTable::default())),
    };
    let label = if key.0 == "file" { key.1 } else { "" };
    let (summary, uptodate): (Bound<'py, PyDict>, Vec<Bound<'py, PyAny>>) = environment_module(py)?
        .getattr("context_uses")?
        .call1((env, text, names.to_vec(), label))?
        .extract()?;
    let mut table = host::UseTable::default();
    if let Some(uses) = summary.get_item("uses")? {
        for (origin, pair) in uses.cast_into::<PyDict>()?.iter() {
            let origin: String = origin.extract()?;
            let (object, value): (Option<String>, Option<String>) = pair.extract()?;
            table.insert(&origin, host::Uses { object, value });
        }
    }
    if let Some(refused) = summary.get_item("refused")?
        && !refused.is_none()
    {
        table.refused = Some(refused.extract()?);
    }
    if let Some(concat) = summary.get_item("concat")?
        && !concat.is_none()
    {
        table.concat = Some(concat.extract()?);
    }
    let table = Arc::new(table);
    let mut checks: Vec<Py<PyAny>> = uptodate.into_iter().map(Bound::unbind).collect();
    if let Some(own) = own {
        checks.push(own.unbind());
    }
    if cache.len() >= READINGS_LIMIT {
        cache.clear();
    }
    cache.set_item(
        cache_key,
        Reading {
            table: Arc::clone(&table),
            uptodate: checks,
        },
    )?;
    Ok(table)
}

/// The render context as template values, and the [`host::UseTable`] the
/// render needs (set it for the render with [`host::set_uses`]).
///
/// A value that is plain data converts as it is ([`host::to_value`]). For
/// the others the template is read first (`read`, only then), and the form
/// that answers every use of the value as the reference does is picked
/// ([`host::form_for`]):
///
/// - a subclass of `str` / `int` / `float` that is not its value (a
///   `(str, Enum)` member): the Python object, unless the template uses its
///   value (an operator, a filter, an argument), where the object's answer
///   would differ - then `TypeError`, naming the use;
/// - an enumeration member (natively its value): its value, unless the
///   template needs the object (`.value`, `.name`, a format) - and
///   `TypeError` when it needs both, or hands it where the reading does not
///   follow;
/// - a Python object, or a container holding one or one of the above: as it
///   is, and what it hands out converts by the same rule, by how the template
///   uses what the attribute, the item, the iteration or the call it comes
///   out of gives.
fn context_values<'py>(
    ctx: &Bound<'py, PyDict>,
    read: impl FnOnce(&[String]) -> PyResult<Arc<host::UseTable>>,
) -> PyResult<(OrderedMap, Option<Arc<host::UseTable>>)> {
    host::begin_render();
    let mut entries = Vec::with_capacity(ctx.len());
    let mut special = Vec::new();
    for (key, value) in ctx.iter() {
        let Ok(key) = key.cast::<PyString>().map(|k| k.to_string()) else {
            return Err(PyTypeError::new_err("keywords must be strings"));
        };
        let scalar = host::classify(&value)?;
        // A float `~` would join otherwise than Python: the template is read
        // for a `~` (only then).
        let odd = match scalar {
            host::Scalar::Plain => host::find_odd_float(&value, 0),
            _ => None,
        };
        if !matches!(scalar, host::Scalar::Plain) || odd.is_some() {
            special.push(key.clone());
        }
        entries.push((key, value, scalar, odd));
    }
    let table = match special.is_empty() {
        true => None,
        false => Some(read(&special)?),
    };
    let unused = host::Uses::default();
    let mut map = OrderedMap::new();
    for (key, value, scalar, odd) in entries {
        if let (Some(odd), Some(table)) = (odd, &table)
            && let Some(concat) = &table.concat
        {
            return Err(host::odd_float_error(
                odd,
                &format!("in the context name {key:?}"),
                concat,
            ));
        }
        let converted = match (&scalar, &table) {
            (host::Scalar::Unfaithful | host::Scalar::Member, Some(table)) => {
                let uses = table.names.get(&key).unwrap_or(&unused);
                let place = format!("the context name {key:?}");
                match host::form_for(&value, Some(uses), table.refused.as_deref(), &place)? {
                    Some(converted) => converted,
                    None => host::to_value(&value)?,
                }
            }
            _ => host::to_value(&value)?,
        };
        map.insert(key, converted);
    }
    Ok((map, table))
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
    /// This provider's readings of its templates ([`reading`]).
    readings: Py<PyDict>,
}

crate::gc::gc_class!(PyJinjaPromptTemplateProvider {
    traverse: [template_dir, registry, readings]
});

/// The Python half of `_env` (`prompts/environment.py`).
const ENVIRONMENT_SOURCE: &str = include_str!("prompts/environment.py");

static ENVIRONMENT_MODULE: PyOnceLock<Py<PyModule>> = PyOnceLock::new();

/// The loader class of `_env` (`environment_loader` of `prompts/environment.py`).
static ENVIRONMENT_LOADER: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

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
    /// The provider's readings ([`reading`]).
    readings: Py<PyDict>,
}

crate::gc::gc_class!(BodyRenderer {
    traverse: [readings]
});

#[pymethods]
impl BodyRenderer {
    /// Compile `body`; Jinja2's `TemplateSyntaxError` when the engine cannot.
    fn check(&self, py: Python<'_>, body: &str) -> PyResult<()> {
        self.inner.check_body(body).map_err(|err| raise(py, err))
    }

    /// Render `body` with `context`, raising what Jinja2's render raises;
    /// `env` reads the body for [`context_values`].
    fn render(
        &self,
        py: Python<'_>,
        body: &str,
        context: Bound<'_, PyDict>,
        env: Bound<'_, PyAny>,
    ) -> PyResult<String> {
        let readings = self.readings.bind(py);
        let (map, table) = context_values(&context, |names| {
            reading(py, readings, &env, ("body", body), names, || {
                Ok(Some((PyString::new(py, body).into_any(), None)))
            })
        })?;
        host::clear_pending();
        let outer = host::set_uses(table);
        let rendered = self.inner.render_body(body, Some(map));
        host::set_uses(outer);
        let rendered = finish(py, rendered);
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
            readings: PyDict::new(py).unbind(),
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
        let file_name = self
            .inner
            .registry()
            .get(&name)
            .cloned()
            .unwrap_or_default();
        // A host that changed `_env` renders with it, as the reference does.
        if let Some(env) = self.env.get(py) {
            let env = env.bind(py);
            if customised(env)? {
                return environment_module(py)?
                    .getattr("reference_render")?
                    .call1((
                        env,
                        name.as_str(),
                        file_name.as_str(),
                        &ctx,
                        self.inner.inject_current_date(),
                    ))?
                    .extract();
            }
        }
        let (map, table) = context_values(&ctx, |names| {
            let env = self.env(py)?;
            let env = env.bind(py);
            let readings = self.readings.bind(py);
            reading(py, readings, env, ("file", &file_name), names, || {
                match env
                    .getattr("loader")?
                    .call_method1("get_source", (env, file_name.as_str()))
                {
                    Ok(found) => Ok(Some((found.get_item(0)?, Some(found.get_item(2)?)))),
                    // The render reports it.
                    Err(_) => Ok(None),
                }
            })
        })?;
        host::clear_pending();
        let outer = host::set_uses(table);
        let rendered = self.inner.render(&name, Some(map));
        host::set_uses(outer);
        let rendered = finish(py, rendered);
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
            let own = py.get_type::<PyAllowlistedLoader>().into_any();
            let class = module_global(py, MODULE, "_AllowlistedFileSystemLoader", || {
                Ok(own.clone())
            })?;
            // The extension's own class: an instance that is also a
            // `jinja2.FileSystemLoader`, as the reference's loader is.
            let class = if class.is(&own) {
                ENVIRONMENT_LOADER
                    .get_or_try_init(py, || -> PyResult<Py<PyAny>> {
                        Ok(environment_module(py)?
                            .getattr("environment_loader")?
                            .call1((&own,))?
                            .unbind())
                    })?
                    .bind(py)
                    .clone()
            } else {
                class
            };
            let loader = class.call1((self.template_dir.bind(py),))?;
            let allowed: Vec<&str> = self
                .inner
                .include_allowlist()
                .iter()
                .map(String::as_str)
                .collect();
            loader.setattr("_allowed_for_include", PyFrozenSet::new(py, &allowed)?)?;
            let entries: Vec<&str> = self.inner.registry().values().map(String::as_str).collect();
            loader.setattr("_entry_point_names", PyFrozenSet::new(py, &entries)?)?;
            if let Ok(own) = loader.cast::<PyAllowlistedLoader>() {
                own.borrow_mut().changed = false;
            }
            let renderer = Py::new(
                py,
                BodyRenderer {
                    inner: Arc::clone(&self.inner),
                    readings: self.readings.clone_ref(py),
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
    subclass,
    weakref
)]
pub(crate) struct PyAllowlistedLoader {
    #[pyo3(get)]
    searchpath: Vec<String>,
    #[pyo3(get)]
    encoding: String,
    #[pyo3(get)]
    followlinks: bool,
    #[pyo3(get, name = "_allowed_for_include")]
    allowed_for_include: Py<PyAny>,
    #[pyo3(get, name = "_entry_point_names")]
    entry_point_names: Py<PyAny>,
    /// Set by any change of the above after the provider set it up: the
    /// native renderer reads its own copy of them, so a provider whose
    /// loader changed renders with Jinja2.
    #[pyo3(get, name = "_changed")]
    changed: bool,
}

crate::gc::gc_class!(PyAllowlistedLoader {
    traverse: [allowed_for_include, entry_point_names]
});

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
            changed: false,
        })
    }

    #[setter]
    fn set_searchpath(&mut self, value: Vec<String>) {
        self.searchpath = value;
        self.changed = true;
    }

    #[setter]
    fn set_encoding(&mut self, value: String) {
        self.encoding = value;
        self.changed = true;
    }

    #[setter]
    fn set_followlinks(&mut self, value: bool) {
        self.followlinks = value;
        self.changed = true;
    }

    #[setter(_allowed_for_include)]
    fn set_allowed_for_include(&mut self, value: Py<PyAny>) {
        self.allowed_for_include = value;
        self.changed = true;
    }

    #[setter(_entry_point_names)]
    fn set_entry_point_names(&mut self, value: Py<PyAny>) {
        self.entry_point_names = value;
        self.changed = true;
    }

    /// Jinja2's `BaseLoader.load`: the template compiled by `environment`
    /// from [`Self::get_source`] (what `get_template` calls).
    #[pyo3(signature = (environment, name, globals=None))]
    fn load<'py>(
        slf: &Bound<'py, Self>,
        environment: Bound<'py, PyAny>,
        name: Bound<'py, PyAny>,
        globals: Option<Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        py.import("jinja2.loaders")?
            .getattr("BaseLoader")?
            .getattr("load")?
            .call1((slf, environment, name, globals))
    }

    /// Jinja2's `FileSystemLoader.list_templates`: every file under the
    /// search path.
    fn list_templates<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        let py = slf.py();
        py.import("jinja2")?
            .getattr("FileSystemLoader")?
            .getattr("list_templates")?
            .call1((slf,))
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
            let uptodate = Bound::new(
                py,
                UpToDate {
                    modified: std::fs::metadata(&path).and_then(|m| m.modified()).ok(),
                    path: path.clone(),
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

/// The `uptodate` callable of a loaded source: the file's mtime unchanged
/// (`os.path.getmtime(filename) == mtime`, read without calling Python).
#[pyclass(frozen)]
struct UpToDate {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
}

impl UpToDate {
    fn fresh(&self) -> bool {
        self.modified.is_some()
            && std::fs::metadata(&self.path)
                .and_then(|m| m.modified())
                .ok()
                == self.modified
    }
}

#[pymethods]
impl UpToDate {
    fn __call__(&self) -> bool {
        self.fresh()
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

/// The protocol the native provider implements as a port.
const PROMPT_PROTOCOL: &str = "protocore.contracts.prompts.IPromptTemplateProvider";

/// The native provider as an implementation of the prompts port: an
/// instance is the crate's provider, unless its host changed `_env` (then it
/// renders with Jinja2 and is taken as a host object).
static NATIVE_PROVIDER: crate::compat::native::NativeClass = crate::compat::native::NativeClass {
    protocol: PROMPT_PROTOCOL,
    class: |py| py.get_type::<PyJinjaPromptTemplateProvider>(),
    methods: crate::compat::native::PROMPT_METHODS,
    native: |obj| {
        let this = obj.cast::<PyJinjaPromptTemplateProvider>().ok()?;
        let py = obj.py();
        if let Some(env) = this.get().env.get(py)
            && customised(env.bind(py)).unwrap_or(true)
        {
            return None;
        }
        let port: Arc<dyn protocore::ports::prompts::PromptTemplateProvider> =
            this.get().inner.clone();
        Some(Box::new(port))
    },
    // Frozen, without a `__dict__`: a Python subclass's overrides are read
    // when it becomes a port.
    watch: |_| None,
};

/// The lane a prompt provider takes as a port (`native`, `partial`), `None`
/// for a host object: what the binding's tests check the registration by.
#[cfg(feature = "rt-testing")]
#[pyfunction]
fn _prompt_provider_lane(obj: &Bound<'_, PyAny>) -> Option<&'static str> {
    crate::compat::native::routed::<dyn protocore::ports::prompts::PromptTemplateProvider, ()>(
        obj,
        PROMPT_PROTOCOL,
        |_| (),
    )
    .map(|(_, lane)| lane.as_str())
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    crate::compat::native::register_native(&NATIVE_PROVIDER);
    #[cfg(feature = "rt-testing")]
    m.add_function(wrap_pyfunction!(_prompt_provider_lane, m)?)?;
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
