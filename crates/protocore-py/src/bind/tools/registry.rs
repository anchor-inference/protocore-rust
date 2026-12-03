// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_registry`: the crate's registry core over the
//! host's tool objects.
//!
//! The catalogue, its generation, the index cache and the three-layer
//! surface are the crate's [`RegistryCore`]; a tool is the host's object,
//! filed under its `name` when registered. What the core asks about a tool —
//! its document (`definition`, `search_hint`), `always_load` — is read off
//! the object with the GIL held and no native lock held. Groups are the
//! facade's `make_tool_group` results, kept as the objects it returned. A
//! host retriever is called with facade `ToolDocument`s.
//!
//! The reference builds its catalogue and its indexes through the names
//! `AnalyzedCatalogue` and `ToolIndex` of this module, so a host can swap
//! either for a subclass that counts or wraps the construction. The registry
//! reads both names when the cache misses (and only then) and, when one is no
//! longer the native class, builds through the class the module holds now;
//! the native object it returns is what the registry keeps, and the crate's
//! own build is what runs otherwise. A subclass that replaces a member the
//! registry would use (`rank`, `fallback`, `documents`, ...) or passes up
//! other arguments than it was made from is refused with `UnbuiltError`:
//! the registry ranks with the crate's code and would never call it. The bundled lexicon a registry takes is the
//! shared `Lexicon.bundled()` instance, so a replaced
//! `Lexicon.from_translations` is called once for every registry.

use std::collections::{BTreeSet, HashMap};
use std::sync::Arc;

use protocore::contracts::tool_registry::ToolVisibilityPolicy;
use protocore::contracts::tool_retrieval::{RetrievalSettings, ToolDocument};
use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::tool_registry::{
    Builders, LexiconChoice, MAX_CACHED_INDEXES, RegistryCore, Snapshot,
};
use protocore::runtime::tool_retrieval::{AnalyzedCatalogue, Lexicon, ToolIndex};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule, PyString, PyTuple, PyType};

use crate::bind::leaves::{add_function, facade_attr};
use crate::bind::tools::retrieval::{
    PyAnalyzedCatalogue, PyLexicon, PyToolIndex, parameter_text, py_document, settings_of,
};
use crate::surface::namespace;

const MODULE: &str = "protocore.runtime.tool_registry";

type Handle = Arc<Py<PyAny>>;

/// The class this module holds under `name` now, when it is not `native`.
fn replaced<'py>(
    py: Python<'py>,
    name: &str,
    native: Bound<'py, PyType>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let current = facade_attr(py, MODULE, name)?;
    Ok((!current.is(&native)).then_some(current))
}

/// `value` as the instance of native class `T` a replaced constructor made.
///
/// The registry keeps the crate's object of it and ranks with the crate's
/// code, so a subclass that replaces a member of the native class (`rank`,
/// `fallback`, `documents`, ...) on the class or the instance would never be
/// called: that is refused with `UnbuiltError`.
fn made<'py, T: pyo3::PyClass + pyo3::type_object::PyTypeInfo>(
    value: Bound<'py, PyAny>,
    class: &str,
) -> PyResult<Bound<'py, T>> {
    let made = value.cast_into::<T>().map_err(|failed| {
        PyTypeError::new_err(format!(
            "{class} built {}, not a {class}",
            failed.into_inner().get_type()
        ))
    })?;
    refuse_replaced_members(made.as_any(), &made.py().get_type::<T>(), class)?;
    Ok(made)
}

/// `UnbuiltError` when `object`, an instance of native class `native` or of a
/// subclass of it, carries its own version of a member of `native`.
fn refuse_replaced_members(
    object: &Bound<'_, PyAny>,
    native: &Bound<'_, PyType>,
    class: &str,
) -> PyResult<()> {
    let class_of = object.get_type();
    let mut owners: Vec<(Bound<'_, PyAny>, String)> = Vec::new();
    if let Some(own) = object.getattr_opt("__dict__")? {
        owners.push((own, "the instance".to_owned()));
    }
    if !class_of.is(native) {
        for base in class_of.mro().iter() {
            if base.is(native) {
                break;
            }
            let name: String = base.getattr("__qualname__")?.extract()?;
            owners.push((base.getattr("__dict__")?, name));
        }
    }
    let members = native.getattr("__dict__")?;
    for (namespace, owner) in owners {
        for key in namespace.try_iter()? {
            let key = key?;
            let Ok(name) = key.extract::<String>() else {
                continue;
            };
            if name.starts_with("__") && name.ends_with("__") {
                continue;
            }
            if members.contains(&key)? {
                crate::surface::unbuilt::note_unbuilt_hit();
                return Err(crate::surface::unbuilt::UnbuiltError::new_err(format!(
                    "a {class} whose {name} is replaced (on {owner}) is not built yet as the \
                     registry's {class}: the registry keeps the native {class} and never calls \
                     the replacement"
                )));
            }
        }
    }
    Ok(())
}

/// The tool's optional multilingual retrieval hint.
#[pyfunction]
fn _search_hint(tool: &Bound<'_, PyAny>) -> PyResult<String> {
    match tool.getattr_opt("search_hint")? {
        Some(raw) if raw.is_instance_of::<PyString>() => raw.extract(),
        _ => Ok(String::new()),
    }
}

fn document_with_name(tool: &Bound<'_, PyAny>, name: String) -> PyResult<ToolDocument> {
    let definition = tool.getattr("definition")?;
    Ok(ToolDocument {
        name,
        description: definition.getattr("description")?.extract()?,
        search_hint: _search_hint(tool)?,
        parameters: parameter_text(&definition.getattr("parameters")?.getattr("properties")?)?,
    })
}

/// The searchable form of ``tool``: its wire text plus hint and parameters.
#[pyfunction]
fn tool_document<'py>(tool: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyAny>> {
    let name: String = tool.getattr("name")?.extract()?;
    py_document(tool.py(), &document_with_name(tool, name)?)
}

fn policy_of(policy: &Bound<'_, PyAny>) -> PyResult<ToolVisibilityPolicy> {
    let set = |name: &str| -> PyResult<BTreeSet<String>> {
        let mut names = BTreeSet::new();
        for item in policy.getattr(name)?.try_iter()? {
            names.insert(item?.extract()?);
        }
        Ok(names)
    };
    Ok(ToolVisibilityPolicy {
        visible: set("visible")?,
        blocked: set("blocked")?,
        run_disabled: Default::default(),
        pinned: set("pinned")?,
        forced_pinned: set("forced_pinned")?,
    })
}

fn names_of(names: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let mut out = Vec::new();
    for item in names.try_iter()? {
        out.push(item?.extract()?);
    }
    Ok(out)
}

/// In-core, thread-safe, BM25-ranked tool catalogue.
#[pyclass(
    frozen,
    subclass,
    name = "ToolRegistry",
    module = "protocore.runtime.tool_registry"
)]
struct PyToolRegistry {
    core: RegistryCore<Handle>,
    groups: LevelLock<HashMap<String, Handle>>,
    retriever: Option<Py<PyAny>>,
    lexicon: Option<Py<PyLexicon>>,
    /// The tuple `_catalogue` last handed out and the crate's catalogue it
    /// wraps: while the registry caches that same catalogue, the attribute
    /// reads as the same object, as the pin's does.
    catalogue_view: LevelLock<Option<CatalogueView>>,
}

/// The tools, groups, retriever and lexicon the registry holds, for the
/// collector (`crate::gc`).
#[pymethods]
impl PyToolRegistry {
    fn __traverse__(&self, visit: pyo3::PyVisit<'_>) -> Result<(), pyo3::PyTraverseError> {
        use crate::gc::Trace;
        crate::gc::guarded(|| {
            let key = std::ptr::from_ref(&self.core) as usize;
            crate::gc::traverse_locked(key, &visit, |visit| {
                self.core.try_each_tool(|tool| tool.trace(visit))
            })?;
            self.groups.trace(&visit)?;
            self.retriever.trace(&visit)?;
            self.lexicon.trace(&visit)
        })
    }
}

/// What `_catalogue` showed for one cached catalogue.
struct CatalogueView {
    generation: u64,
    inner: Arc<AnalyzedCatalogue>,
    tuple: Py<PyTuple>,
}

impl PyToolRegistry {
    fn tools<'py>(py: Python<'py>, found: Vec<(String, Handle)>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, found.into_iter().map(|(_, tool)| tool.clone_ref(py)))
    }

    fn document_of(py: Python<'_>) -> impl Fn(&str, &Handle) -> PyResult<ToolDocument> + '_ {
        move |name, tool| document_with_name(tool.bind(py), name.to_owned())
    }

    #[allow(clippy::type_complexity)]
    fn host_rank<'a>(
        &'a self,
        py: Python<'a>,
    ) -> Option<impl Fn(&str, &[ToolDocument], i64) -> PyResult<Vec<String>> + 'a> {
        self.retriever.as_ref().map(move |retriever| {
            move |query: &str, documents: &[ToolDocument], limit: i64| {
                let made = documents
                    .iter()
                    .map(|document| py_document(py, document))
                    .collect::<PyResult<Vec<_>>>()?;
                names_of(
                    &retriever
                        .bind(py)
                        .call_method1("rank", (query, PyList::new(py, made)?, limit))?,
                )
            }
        })
    }

    fn settings(retrieval: Option<&Bound<'_, PyAny>>) -> PyResult<Option<RetrievalSettings>> {
        match retrieval {
            Some(value) if !value.is_none() => Ok(Some(settings_of(value)?)),
            _ => Ok(None),
        }
    }

    /// The settings object an index is built for: the caller's, else the
    /// registry's defaults.
    fn settings_object<'py>(
        py: Python<'py>,
        given: Option<&Bound<'py, PyAny>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        match given {
            Some(value) if !value.is_none() => Ok(value.clone()),
            _ => {
                let constants =
                    facade_attr(py, "protocore.contracts.runtime_constants", "LoopConstants")?
                        .call0()?;
                facade_attr(
                    py,
                    "protocore.contracts.tool_retrieval",
                    "RetrievalSettings",
                )?
                .call_method1("from_constants", (constants,))
            }
        }
    }

    /// Run `run` with its builds routed through the names this module holds.
    fn built<R>(
        &self,
        py: Python<'_>,
        settings: Option<&Bound<'_, PyAny>>,
        run: impl FnOnce(&Builders<'_, PyErr>) -> PyResult<R>,
    ) -> PyResult<R> {
        let catalogue = |documents: Vec<ToolDocument>| -> PyResult<Arc<AnalyzedCatalogue>> {
            let native = py.get_type::<PyAnalyzedCatalogue>();
            let Some(class) = replaced(py, "AnalyzedCatalogue", native)? else {
                return Ok(Arc::new(AnalyzedCatalogue::new(documents)));
            };
            // In the order the tools were registered, as the reference
            // reads them off its dict (`tools.values()`).
            let given = documents
                .iter()
                .map(|document| py_document(py, document))
                .collect::<PyResult<Vec<_>>>()?;
            let object = class.call1((PyList::new(py, given)?,))?;
            Ok(made::<PyAnalyzedCatalogue>(object, "AnalyzedCatalogue")?
                .get()
                .inner
                .clone())
        };
        let index = |catalogue: Arc<AnalyzedCatalogue>,
                     rust_settings: RetrievalSettings,
                     lexicon: Option<Arc<Lexicon>>|
         -> PyResult<Arc<ToolIndex>> {
            let native = py.get_type::<PyToolIndex>();
            let Some(class) = replaced(py, "ToolIndex", native)? else {
                return Ok(Arc::new(ToolIndex::new(catalogue, rust_settings, lexicon)));
            };
            let wrapped = Py::new(py, PyAnalyzedCatalogue::of(catalogue))?;
            let lexicon = match (&lexicon, &self.lexicon) {
                (None, _) => None,
                (Some(_), Some(given)) => Some(given.clone_ref(py)),
                (Some(_), None) => Some(PyLexicon::bundled_instance(py)?),
            };
            let object = class.call1((wrapped, Self::settings_object(py, settings)?, lexicon))?;
            Ok(made::<PyToolIndex>(object, "ToolIndex")?
                .get()
                .inner
                .clone())
        };
        let lexicon = || -> PyResult<Arc<Lexicon>> {
            Ok(PyLexicon::bundled_instance(py)?.get().inner.clone())
        };
        run(&Builders {
            catalogue: Some(&catalogue),
            index: Some(&index),
            lexicon: Some(&lexicon),
        })
    }

    fn wrap_index(
        &self,
        py: Python<'_>,
        index: Arc<protocore::runtime::tool_retrieval::ToolIndex>,
        settings: Py<PyAny>,
    ) -> PyResult<PyToolIndex> {
        let catalogue = Py::new(py, PyAnalyzedCatalogue::of(index.catalogue().clone()))?;
        let lexicon = match index.lexicon() {
            None => None,
            Some(_) => match &self.lexicon {
                Some(given) => Some(given.clone_ref(py)),
                None => Some(PyLexicon::bundled_instance(py)?),
            },
        };
        Ok(PyToolIndex::wrap(py, index, catalogue, settings, lexicon))
    }
}

#[pymethods]
impl PyToolRegistry {
    #[new]
    #[pyo3(signature = (tools=None, **options))]
    fn new(
        tools: Option<&Bound<'_, PyAny>>,
        options: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Self> {
        // `lexicon` defaults to the string "bundled" and `None` turns
        // expansion off, so an omitted keyword and `None` differ.
        let mut lexicon: Option<Bound<'_, PyAny>> = None;
        let mut retriever: Option<Bound<'_, PyAny>> = None;
        if let Some(options) = options {
            for (key, value) in options.iter() {
                match key.extract::<String>()?.as_str() {
                    "lexicon" => lexicon = Some(value),
                    "retriever" => retriever = Some(value),
                    other => {
                        return Err(crate::types::interpreter::unexpected_keyword(
                            key.py(),
                            "ToolRegistry.__init__",
                            ["self", "tools", "lexicon", "retriever"],
                            other,
                        ));
                    }
                }
            }
        }
        let (choice, given) = match lexicon {
            None => (LexiconChoice::Bundled, None),
            Some(value) if value.is_none() => (LexiconChoice::Off, None),
            Some(value) => match value.cast::<PyLexicon>() {
                Ok(given) => (
                    LexiconChoice::Given(given.get().inner.clone()),
                    Some(given.clone().unbind()),
                ),
                // Anything else the reference treats as "bundled" when it
                // equals the string, and as no lexicon object otherwise.
                Err(_)
                    if value
                        .extract::<String>()
                        .is_ok_and(|text| text == "bundled") =>
                {
                    (LexiconChoice::Bundled, None)
                }
                Err(_) => (LexiconChoice::Off, None),
            },
        };
        let this = Self {
            core: RegistryCore::new(choice),
            groups: LevelLock::new(Level::Cell, HashMap::new()),
            catalogue_view: LevelLock::new(Level::Cell, None),
            retriever: retriever
                .filter(|value| !value.is_none())
                .map(Bound::unbind),
            lexicon: given,
        };
        if let Some(tools) = tools.filter(|value| !value.is_none()) {
            for tool in tools.try_iter()? {
                let tool = tool?;
                let name: String = tool.getattr("name")?.extract()?;
                this.core.register(name, Arc::new(tool.unbind()));
            }
        }
        Ok(this)
    }

    /// Register a tool; idempotent on ``Tool.name``.
    fn register(&self, tool: Bound<'_, PyAny>) -> PyResult<()> {
        let name: String = tool.getattr("name")?.extract()?;
        self.core.register(name, Arc::new(tool.unbind()));
        Ok(())
    }

    /// Remove a tool by name. Idempotent — no error if absent.
    fn unregister(&self, name: &str) {
        self.core.unregister(name);
    }

    /// Fetch tool by name; ``None`` if not registered.
    fn get(&self, py: Python<'_>, name: &str) -> Option<Py<PyAny>> {
        self.core.get(name).map(|tool| tool.clone_ref(py))
    }

    /// Declare a tool group, replacing any earlier declaration of ``name``.
    #[pyo3(signature = (name, description, *, dynamic=false, prefix=None, load="auto", instructions=""))]
    #[allow(clippy::too_many_arguments)]
    fn declare_group(
        &self,
        py: Python<'_>,
        name: &str,
        description: &str,
        dynamic: bool,
        prefix: Option<&str>,
        load: &str,
        instructions: &str,
    ) -> PyResult<()> {
        let kwargs = PyDict::new(py);
        kwargs.set_item("dynamic", dynamic)?;
        kwargs.set_item("prefix", prefix)?;
        kwargs.set_item("load", load)?;
        kwargs.set_item("instructions", instructions)?;
        let group = facade_attr(py, "protocore.contracts.tool_registry", "make_tool_group")?
            .call((name, description), Some(&kwargs))?;
        let dropped = self
            .groups
            .with(|groups| groups.insert(name.to_owned(), Arc::new(group.unbind())));
        drop(dropped);
        Ok(())
    }

    /// Forget a group; idempotent.
    fn undeclare_group(&self, name: &str) {
        let dropped = self.groups.with(|groups| groups.remove(name));
        drop(dropped);
    }

    /// Every declared group, sorted by name.
    fn tool_groups<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let mut groups: Vec<(String, Handle)> = self.groups.with(|groups| {
            groups
                .iter()
                .map(|(name, group)| (name.clone(), group.clone()))
                .collect()
        });
        groups.sort_by(|left, right| left.0.cmp(&right.0));
        Self::tools(py, groups)
    }

    /// All registered tools, sorted by ``Tool.name`` ASC.
    fn list_all<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        Self::tools(py, self.core.list_all())
    }

    /// List tools visible to a tenant after the visibility policy filter.
    fn list_for_tenant<'py>(
        &self,
        py: Python<'py>,
        tenant_id: &Bound<'_, PyAny>,
        policy: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let _ = tenant_id;
        Self::tools(py, self.core.list_for_tenant(&policy_of(policy)?))
    }

    /// Resolve a list of names to tools, unknown names dropped, by name.
    fn filter_by_whitelist<'py>(
        &self,
        py: Python<'py>,
        names: &Bound<'_, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        Self::tools(py, self.core.filter_by_whitelist(&names_of(names)?))
    }

    /// The ``top_k`` tools that best match ``query``, best first.
    #[pyo3(signature = (query, *, top_k, tenant_id="", whitelist=None, policy=None, retrieval=None))]
    #[allow(clippy::too_many_arguments)]
    fn search<'py>(
        &self,
        py: Python<'py>,
        query: &str,
        top_k: i64,
        tenant_id: &str,
        whitelist: Option<&Bound<'_, PyAny>>,
        policy: Option<&Bound<'_, PyAny>>,
        retrieval: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        let _ = tenant_id;
        let whitelist = whitelist
            .filter(|value| !value.is_none())
            .map(names_of)
            .transpose()?;
        let policy = policy
            .filter(|value| !value.is_none())
            .map(policy_of)
            .transpose()?;
        let settings = Self::settings(retrieval)?;
        let document_of = Self::document_of(py);
        let host = self.host_rank(py);
        let found = self.built(py, retrieval, |builders| {
            self.core.search_with(
                query,
                top_k,
                whitelist.as_deref(),
                policy.as_ref(),
                settings.as_ref(),
                &document_of,
                host.as_ref()
                    .map(|f| f as &dyn Fn(&str, &[ToolDocument], i64) -> PyResult<Vec<String>>),
                builders,
            )
        })?;
        Self::tools(py, found)
    }

    /// 3-layer filter: policy → clipping → progressive discovery.
    #[pyo3(signature = (tenant_id, policy, *, query="", top_k=None, retrieval=None))]
    fn compute_effective_surface<'py>(
        &self,
        py: Python<'py>,
        tenant_id: &Bound<'_, PyAny>,
        policy: &Bound<'_, PyAny>,
        query: &str,
        top_k: Option<i64>,
        retrieval: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Bound<'py, PyList>> {
        let _ = tenant_id;
        let policy = policy_of(policy)?;
        let settings = Self::settings(retrieval)?;
        let document_of = Self::document_of(py);
        let always_load = |tool: &Handle| -> PyResult<bool> {
            match tool.bind(py).getattr_opt("always_load")? {
                Some(value) => value.is_truthy(),
                None => Ok(false),
            }
        };
        let host = self.host_rank(py);
        let chosen = self.built(py, retrieval, |builders| {
            self.core.compute_effective_surface_with(
                &policy,
                query,
                top_k,
                settings.as_ref(),
                &document_of,
                &always_load,
                host.as_ref()
                    .map(|f| f as &dyn Fn(&str, &[ToolDocument], i64) -> PyResult<Vec<String>>),
                builders,
            )
        })?;
        let definitions = chosen
            .into_iter()
            .map(|(_, tool)| tool.bind(py).getattr("definition"))
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, definitions)
    }

    /// The catalogue and its generation, read together.
    fn _snapshot<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        let snapshot = self.core.snapshot();
        let tools = PyDict::new(py);
        // `dict(self._tools)`: in the order the tools were registered.
        for (name, tool) in &snapshot.tools {
            tools.set_item(name, tool.clone_ref(py))?;
        }
        PyTuple::new(
            py,
            [
                snapshot.generation.into_pyobject(py)?.into_any(),
                tools.into_any(),
            ],
        )
    }

    /// The index of this catalogue generation under ``settings``.
    fn _index_for(
        &self,
        py: Python<'_>,
        generation: u64,
        tools: &Bound<'_, PyDict>,
        settings: &Bound<'_, PyAny>,
    ) -> PyResult<PyToolIndex> {
        let mut handles = indexmap::IndexMap::new();
        for (name, tool) in tools.iter() {
            handles.insert(name.extract::<String>()?, Arc::new(tool.unbind()));
        }
        let snapshot = Snapshot {
            generation,
            tools: handles,
        };
        let rust_settings = settings_of(settings)?;
        let index = self.built(py, Some(settings), |builders| {
            self.core.index_for_with(
                snapshot.generation,
                &snapshot.tools,
                &rust_settings,
                &Self::document_of(py),
                builders,
            )
        })?;
        self.wrap_index(py, index, settings.clone().unbind())
    }

    /// The indexes cached for the current catalogue, oldest first.
    #[getter]
    fn _indexes<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let indexes = self
            .core
            .cached_indexes()
            .into_iter()
            .map(|index| self.wrap_index(py, index, py.None()))
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, indexes)
    }

    /// The cached catalogue and its generation, or ``None``.
    #[getter]
    fn _catalogue<'py>(&self, py: Python<'py>) -> PyResult<Option<Bound<'py, PyTuple>>> {
        let Some((generation, catalogue)) = self.core.cached_catalogue() else {
            return Ok(None);
        };
        let held = self.catalogue_view.with(|view| {
            view.as_ref()
                .filter(|held| {
                    held.generation == generation && Arc::ptr_eq(&held.inner, &catalogue)
                })
                .map(|held| held.tuple.clone_ref(py))
        });
        if let Some(tuple) = held {
            return Ok(Some(tuple.into_bound(py)));
        }
        let wrapped = Py::new(py, PyAnalyzedCatalogue::of(catalogue.clone()))?;
        let tuple = PyTuple::new(
            py,
            [
                generation.into_pyobject(py)?.into_any(),
                wrapped.into_bound(py).into_any(),
            ],
        )?;
        let replaced = self.catalogue_view.with(|view| {
            view.replace(CatalogueView {
                generation,
                inner: catalogue,
                tuple: tuple.clone().unbind(),
            })
        });
        drop(replaced);
        Ok(Some(tuple))
    }

    /// `RetrievalSettings.from_constants(LoopConstants())`: what a search
    /// without settings of its own uses.
    #[getter]
    fn _default_settings<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let constants =
            facade_attr(py, "protocore.contracts.runtime_constants", "LoopConstants")?.call0()?;
        facade_attr(
            py,
            "protocore.contracts.tool_retrieval",
            "RetrievalSettings",
        )?
        .call_method1("from_constants", (constants,))
    }

    #[getter]
    fn _generation(&self) -> u64 {
        self.core.generation()
    }

    #[getter]
    fn _retriever(&self, py: Python<'_>) -> Option<Py<PyAny>> {
        self.retriever
            .as_ref()
            .map(|retriever| retriever.clone_ref(py))
    }

    #[getter]
    fn _lexicon(&self, py: Python<'_>) -> PyResult<Option<Py<PyLexicon>>> {
        if let Some(given) = &self.lexicon {
            return Ok(Some(given.clone_ref(py)));
        }
        match self.core.lexicon() {
            Some(_) => Ok(Some(PyLexicon::bundled_instance(py)?)),
            None => Ok(None),
        }
    }

    fn __len__(&self) -> usize {
        self.core.len()
    }

    fn __contains__(&self, name: &Bound<'_, PyAny>) -> bool {
        name.extract::<String>()
            .is_ok_and(|name| self.core.contains(&name))
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let ns = namespace::module(m, MODULE)?;
    ns.add("_MAX_CACHED_INDEXES", MAX_CACHED_INDEXES)?;
    ns.add_class::<PyToolRegistry>()?;
    for function in [
        wrap_pyfunction!(_search_hint, &ns)?,
        wrap_pyfunction!(tool_document, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
