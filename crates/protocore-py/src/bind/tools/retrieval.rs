// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.runtime.tool_retrieval`: the lexicon, the analysed catalogue,
//! the index, the fallback and the helpers, over the crate's.
//!
//! A document is any object with the four attributes of `ToolDocument`; the
//! catalogue keeps the objects it was given (in name order) and hands them
//! back as `documents`, and builds the crate's copy of each to analyse. The
//! process-wide caches are the crate's: `_analyze_document` and `_stem` are
//! callables with the `cache_info()` / `cache_clear()` of the reference's
//! `functools` caches; `_bundled_lexicon()` is the shared `Lexicon.bundled()`
//! instance, which `cache_clear()` forgets.
//!
//! A Python subclass of a native class is made by the native `__new__` from
//! the arguments the call gave; its `__init__` runs afterwards, and the
//! native `__init__` its `super().__init__(...)` reaches builds nothing. A
//! subclass counts or wraps a construction; one that passes up arguments
//! other than the ones the object was made from (documents filtered, other
//! settings) would be built from the originals, so that native `__init__`
//! refuses it with `UnbuiltError` instead.

use std::collections::HashSet;
use std::sync::Arc;

use protocore::contracts::tool_retrieval::{RetrievalSettings, ToolDocument};
use protocore::exec::lock::{Level, LevelLock};
use protocore::runtime::tool_retrieval as core;
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::sync::PyOnceLock;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PySet, PyTuple, PyType};

use crate::bind::leaves::{add_function, facade_attr};
use crate::bind::tools::text::compile;
use crate::gc::TracedCell;
use crate::surface::namespace;

pub(crate) const MODULE: &str = "protocore.runtime.tool_retrieval";

fn string_attr(object: &Bound<'_, PyAny>, name: &str) -> PyResult<String> {
    object.getattr(name)?.extract()
}

/// `UnbuiltError`: `class` (a subclass of native `native`) passed up to the
/// native `__init__` other arguments than the ones the object was made from.
fn refuse_other_arguments(object: &Bound<'_, PyAny>, native: &str, what: &str) -> PyErr {
    crate::surface::unbuilt::note_unbuilt_hit();
    let class = object
        .get_type()
        .qualname()
        .map_or_else(|_| native.to_owned(), |name| name.to_string());
    crate::surface::unbuilt::UnbuiltError::new_err(format!(
        "{native}.__init__ of {class} with {what} other than the ones the object was \
         constructed with is not built yet: the native {native} is built by __new__ from the \
         constructor's arguments, and what __init__ is given would be ignored"
    ))
}

/// The positional-or-keyword argument `name` at `index` of a native
/// `__init__`'s `*args, **kwargs`.
fn init_argument<'py>(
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

/// The crate's copy of a `ToolDocument`-shaped object.
pub(crate) fn document_of(object: &Bound<'_, PyAny>) -> PyResult<ToolDocument> {
    Ok(ToolDocument {
        name: string_attr(object, "name")?,
        description: string_attr(object, "description")?,
        search_hint: string_attr(object, "search_hint")?,
        parameters: string_attr(object, "parameters")?,
    })
}

/// A facade `ToolDocument` of the crate's.
pub(crate) fn py_document<'py>(
    py: Python<'py>,
    document: &ToolDocument,
) -> PyResult<Bound<'py, PyAny>> {
    facade_attr(py, "protocore.contracts.tool_retrieval", "ToolDocument")?.call1((
        &document.name,
        &document.description,
        &document.search_hint,
        &document.parameters,
    ))
}

/// The crate's copy of a `RetrievalSettings`-shaped object.
pub(crate) fn settings_of(object: &Bound<'_, PyAny>) -> PyResult<RetrievalSettings> {
    let float = |name: &str| -> PyResult<f64> { object.getattr(name)?.extract() };
    Ok(RetrievalSettings {
        name_weight: float("name_weight")?,
        search_hint_weight: float("search_hint_weight")?,
        summary_weight: float("summary_weight")?,
        description_weight: float("description_weight")?,
        parameters_weight: float("parameters_weight")?,
        bm25_k1: float("bm25_k1")?,
        bm25_b: float("bm25_b")?,
        lexicon_weight: float("lexicon_weight")?,
        fusion_rank_constant: object.getattr("fusion_rank_constant")?.extract()?,
    })
}

fn allowed_of(allowed: Option<&Bound<'_, PyAny>>) -> PyResult<Option<HashSet<String>>> {
    match allowed {
        None => Ok(None),
        Some(value) if value.is_none() => Ok(None),
        Some(value) => {
            let mut names = HashSet::new();
            for item in value.try_iter()? {
                names.insert(item?.extract::<String>()?);
            }
            Ok(Some(names))
        }
    }
}

// ---------------------------------------------------------------------------
// Helpers
// ---------------------------------------------------------------------------

/// The first sentence of ``description``, and everything after it.
#[pyfunction]
fn split_summary(description: &str) -> (String, String) {
    core::split_summary(description)
}

/// ``Name(param1, param2*) — first sentence``: a tool in one line.
#[pyfunction]
pub(crate) fn tool_line(definition: &Bound<'_, PyAny>) -> PyResult<String> {
    let parameters = definition.getattr("parameters")?;
    let mut required: HashSet<String> = HashSet::new();
    for item in parameters.getattr("required")?.try_iter()? {
        required.insert(item?.extract()?);
    }
    let mut params: Vec<String> = Vec::new();
    for item in parameters.getattr("properties")?.try_iter()? {
        let name: String = item?.extract()?;
        params.push(if required.contains(&name) {
            format!("{name}*")
        } else {
            name
        });
    }
    let name: String = definition.getattr("name")?.str()?.extract()?;
    let signature = format!("{name}({})", params.join(", "));
    let description: String = definition.getattr("description")?.extract()?;
    let (summary, _) = core::split_summary(&description);
    Ok(if summary.is_empty() {
        signature
    } else {
        format!("{signature} — {summary}")
    })
}

/// Parameter names and their descriptions from a JSON-Schema ``properties`` map.
#[pyfunction]
pub(crate) fn parameter_text(properties: &Bound<'_, PyAny>) -> PyResult<String> {
    let py = properties.py();
    let mapping = py.import("collections.abc")?.getattr("Mapping")?;
    let mut words: Vec<String> = Vec::new();
    for pair in properties.call_method0("items")?.try_iter()? {
        let (name, spec): (Bound<'_, PyAny>, Bound<'_, PyAny>) = pair?.extract()?;
        words.push(name.extract()?);
        if spec.is_instance(&mapping)? {
            let description = spec.call_method1("get", ("description",))?;
            if let Ok(text) = description.extract::<String>()
                && !text.is_empty()
            {
                words.push(text);
            }
        }
    }
    Ok(words.join(" "))
}

/// Imperative forms of ``word`` if it looks like a Russian infinitive, else none.
#[pyfunction]
fn _imperatives(py: Python<'_>, word: &str) -> PyResult<Py<PyTuple>> {
    Ok(PyTuple::new(py, core::imperatives(word))?.unbind())
}

/// Whether the two share a prefix long enough to absorb an inflectional ending.
#[pyfunction]
fn _shares_long_prefix(query_token: &str, word: &str) -> bool {
    core::shares_long_prefix_of(query_token, word)
}

/// Stem -> occurrences in ``text``.
#[pyfunction]
fn _analyze_field<'py>(py: Python<'py>, text: &str) -> PyResult<Bound<'py, PyAny>> {
    let counts = PyDict::new(py);
    for (term, count) in core::analyze_field(text) {
        counts.set_item(term, count)?;
    }
    py.import("collections")?
        .getattr("Counter")?
        .call1((counts,))
}

/// Names of ``documents`` by loose token overlap with ``query``; best first.
#[pyfunction]
#[pyo3(signature = (query, documents, *, limit))]
fn normalized_fallback_match(
    query: &str,
    documents: &Bound<'_, PyAny>,
    limit: i64,
) -> PyResult<Vec<String>> {
    let mut made = Vec::new();
    for document in documents.try_iter()? {
        made.push(document_of(&document?)?);
    }
    Ok(core::normalized_fallback_match(query, &made, limit))
}

// ---------------------------------------------------------------------------
// Caches
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq)]
enum Cached {
    AnalyzeDocument,
    Stem,
    BundledLexicon,
}

static BUNDLED: LevelLock<Option<Py<PyLexicon>>> = LevelLock::new(Level::Cell, None);

/// The `classmethod` object `Lexicon.from_translations` was installed as.
static FROM_TRANSLATIONS: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// Whether `Lexicon.from_translations` is still the one installed at import.
fn from_translations_untouched(py: Python<'_>) -> PyResult<bool> {
    let Some(installed) = FROM_TRANSLATIONS.get(py) else {
        return Ok(true);
    };
    let held = py
        .get_type::<PyLexicon>()
        .getattr("__dict__")?
        .get_item("from_translations")?;
    Ok(held.is(installed))
}

/// The shared `Lexicon.bundled()` instance.
///
/// The reference builds it as `Lexicon.from_translations(<the bundled
/// JSON>)`, so a host that replaced that classmethod sees one call, and the
/// crate's own bundled lexicon stands in while it is untouched.
fn bundled(py: Python<'_>) -> PyResult<Py<PyLexicon>> {
    if let Some(found) = BUNDLED.with(|slot| slot.as_ref().map(|lexicon| lexicon.clone_ref(py))) {
        return Ok(found);
    }
    let made = if from_translations_untouched(py)? {
        Py::new(
            py,
            PyLexicon {
                inner: core::Lexicon::bundled(),
            },
        )?
    } else {
        let translations = py
            .import("json")?
            .call_method1("loads", (core::BUNDLED_LEXICON_JSON,))?;
        py.get_type::<PyLexicon>()
            .call_method1("from_translations", (translations,))?
            .cast_into::<PyLexicon>()
            .map_err(|failed| {
                PyTypeError::new_err(format!(
                    "Lexicon.from_translations built {}, not a Lexicon",
                    failed.into_inner().get_type()
                ))
            })?
            .unbind()
    };
    Ok(BUNDLED.with(|slot| slot.get_or_insert(made).clone_ref(py)))
}

/// A process-wide cache of the crate, as the reference's `functools` cache reads.
#[pyclass(
    frozen,
    name = "_NativeCache",
    module = "protocore.runtime.tool_retrieval"
)]
struct PyCached {
    kind: Cached,
}

#[pymethods]
impl PyCached {
    fn __call__(&self, py: Python<'_>, argument: Option<&Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        match (self.kind, argument) {
            (Cached::AnalyzeDocument, Some(document)) => {
                let analysed = core::analyze_document(&document_of(document)?);
                Ok(analyzed_document(py, &analysed)?.unbind())
            }
            (Cached::Stem, Some(token)) => Ok(core::cached_stem(&token.extract::<String>()?)
                .into_pyobject(py)?
                .into_any()
                .unbind()),
            (Cached::BundledLexicon, None) => Ok(bundled(py)?.into_any()),
            _ => Err(PyTypeError::new_err("wrong number of arguments")),
        }
    }

    fn cache_info<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let info = py.import("functools")?.getattr("_CacheInfo")?;
        match self.kind {
            Cached::AnalyzeDocument => {
                let found = core::analyze_document_cache_info();
                info.call1((found.hits, found.misses, found.maxsize, found.currsize))
            }
            Cached::Stem => {
                let found = core::stem_cache_info();
                info.call1((found.hits, found.misses, found.maxsize, found.currsize))
            }
            Cached::BundledLexicon => {
                let held = BUNDLED.with(|slot| usize::from(slot.is_some()));
                info.call1((0, held, py.None(), held))
            }
        }
    }

    fn cache_clear(&self) {
        match self.kind {
            Cached::AnalyzeDocument => core::analyze_document_cache_clear(),
            Cached::Stem => core::stem_cache_clear(),
            Cached::BundledLexicon => {
                let dropped = BUNDLED.with(Option::take);
                drop(dropped);
            }
        }
    }
}

// ---------------------------------------------------------------------------
// Lexicon
// ---------------------------------------------------------------------------

/// Russian stem -> the English stems a Russian query word expands to.
#[pyclass(
    frozen,
    subclass,
    name = "Lexicon",
    module = "protocore.runtime.tool_retrieval"
)]
pub(crate) struct PyLexicon {
    pub(crate) inner: Arc<core::Lexicon>,
}

impl PyLexicon {
    /// The shared `Lexicon.bundled()` instance.
    pub(crate) fn bundled_instance(py: Python<'_>) -> PyResult<Py<PyLexicon>> {
        bundled(py)
    }
}

/// Build from ``{english word: [russian word or phrase, ...]}``.
///
/// Installed as `Lexicon.from_translations` inside a real `classmethod`, so
/// the attribute has the `__func__` of the reference's and a host can wrap
/// it as it can wrap the reference's.
#[pyfunction]
#[pyo3(name = "from_translations", signature = (_cls, translations))]
fn lexicon_from_translations(
    _cls: &Bound<'_, PyType>,
    translations: &Bound<'_, PyAny>,
) -> PyResult<PyLexicon> {
    let mut owned: Vec<(String, Vec<String>)> = Vec::new();
    for pair in translations.call_method0("items")?.try_iter()? {
        let (english, phrases): (String, Bound<'_, PyAny>) = pair?.extract()?;
        let mut items = Vec::new();
        for phrase in phrases.try_iter()? {
            items.push(phrase?.extract::<String>()?);
        }
        owned.push((english, items));
    }
    let lexicon = core::Lexicon::from_translations(
        owned
            .iter()
            .map(|(english, phrases)| (english.as_str(), phrases.iter().map(String::as_str))),
    );
    Ok(PyLexicon {
        inner: Arc::new(lexicon),
    })
}

/// The `(source, targets)` pairs of a `Lexicon(expansions)` mapping.
fn lexicon_pairs(expansions: &Bound<'_, PyAny>) -> PyResult<Vec<(String, Vec<String>)>> {
    let mut pairs: Vec<(String, Vec<String>)> = Vec::new();
    for pair in expansions.call_method0("items")?.try_iter()? {
        let (source, targets): (String, Bound<'_, PyAny>) = pair?.extract()?;
        let mut items = Vec::new();
        for target in targets.try_iter()? {
            items.push(target?.extract::<String>()?);
        }
        pairs.push((source, items));
    }
    Ok(pairs)
}

/// Put `Lexicon.from_translations` on the class as a `classmethod`.
fn install_from_translations(py: Python<'_>, ns: &Bound<'_, PyModule>) -> PyResult<()> {
    let function = wrap_pyfunction!(lexicon_from_translations, ns)?;
    let installed = py
        .import("builtins")?
        .getattr("classmethod")?
        .call1((function,))?;
    py.get_type::<PyLexicon>()
        .setattr("from_translations", &installed)?;
    let _ = FROM_TRANSLATIONS.set(py, installed.unbind());
    Ok(())
}

#[pymethods]
impl PyLexicon {
    /// The state is made by `__new__`; this is what a subclass's
    /// `super().__init__(...)` reaches, with the arguments its `__init__` got.
    /// A subclass that passes up other expansions is refused (see the module
    /// notes); the native class itself got the same arguments in `__new__`.
    #[pyo3(signature = (*args, **kwargs))]
    fn __init__(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        if slf.get_type().is(slf.py().get_type::<Self>()) {
            return Ok(());
        }
        let Some(expansions) = init_argument(args, kwargs, 0, "expansions")? else {
            return Err(refuse_other_arguments(
                slf.as_any(),
                "Lexicon",
                "no expansions",
            ));
        };
        let given = core::Lexicon::new(lexicon_pairs(&expansions)?);
        if given.expansions() != slf.get().inner.expansions() {
            return Err(refuse_other_arguments(
                slf.as_any(),
                "Lexicon",
                "expansions",
            ));
        }
        Ok(())
    }

    #[new]
    fn new(expansions: &Bound<'_, PyAny>) -> PyResult<Self> {
        Ok(Self {
            inner: Arc::new(core::Lexicon::new(lexicon_pairs(expansions)?)),
        })
    }

    /// The Russian-to-English lexicon shipped with the package, built once.
    #[classmethod]
    fn bundled(cls: &Bound<'_, PyType>) -> PyResult<Py<PyLexicon>> {
        bundled(cls.py())
    }

    /// English stems ``term`` expands to; empty when it has none.
    fn expand<'py>(&self, py: Python<'py>, term: &str) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.expand(term))
    }

    fn __len__(&self) -> usize {
        self.inner.len()
    }

    /// A read-only view of the expansions.
    #[getter]
    fn _expansions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
        let expansions = PyDict::new(py);
        let mut sources: Vec<&String> = self.inner.expansions().keys().collect();
        sources.sort();
        for source in sources {
            expansions.set_item(source, PyTuple::new(py, &self.inner.expansions()[source])?)?;
        }
        py.import("types")?
            .getattr("MappingProxyType")?
            .call1((expansions,))
    }
}

// ---------------------------------------------------------------------------
// Analysis
// ---------------------------------------------------------------------------

static ANALYZED_DOCUMENT: PyOnceLock<Py<PyAny>> = PyOnceLock::new();

/// The pin's `_AnalyzedDocument`, a frozen slotted dataclass, as
/// `dataclasses` makes it (made in `dataclasses`, whose namespace the string
/// annotations are read against, and moved).
fn analyzed_document_class(py: Python<'_>) -> PyResult<&Bound<'_, PyAny>> {
    ANALYZED_DOCUMENT
        .get_or_try_init(py, || {
            let fields = PyList::new(
                py,
                [
                    ("lengths", "tuple[int, int, int, int, int]"),
                    ("terms", "tuple[tuple[str, _Frequencies], ...]"),
                ],
            )?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("frozen", true)?;
            kwargs.set_item("slots", true)?;
            kwargs.set_item("module", "dataclasses")?;
            let class = py
                .import("dataclasses")?
                .getattr("make_dataclass")?
                .call(("_AnalyzedDocument", fields), Some(&kwargs))?;
            class.setattr(
                "__doc__",
                "What analysis makes of one tool, independent of any catalogue.",
            )?;
            class.setattr("__module__", MODULE)?;
            Ok::<_, PyErr>(class.unbind())
        })
        .map(|class| class.bind(py))
}

fn analyzed_document<'py>(
    py: Python<'py>,
    analysed: &core::AnalyzedDocument,
) -> PyResult<Bound<'py, PyAny>> {
    let terms = analysed
        .terms
        .iter()
        .map(|(term, frequencies)| Ok((term.as_str(), PyTuple::new(py, frequencies)?)))
        .collect::<PyResult<Vec<_>>>()?;
    analyzed_document_class(py)?.call1((
        PyTuple::new(py, analysed.lengths)?,
        PyTuple::new(py, terms)?,
    ))
}

/// The analysed text of a catalogue: what is expensive and settings-independent.
#[pyclass(
    frozen,
    subclass,
    name = "AnalyzedCatalogue",
    module = "protocore.runtime.tool_retrieval"
)]
pub(crate) struct PyAnalyzedCatalogue {
    pub(crate) inner: Arc<core::AnalyzedCatalogue>,
    /// The documents given, in name order; for a catalogue a registry built,
    /// facade `ToolDocument`s of the crate's copies, made on first read.
    documents: TracedCell<Py<PyTuple>>,
    fallback: TracedCell<Py<PyFallbackMatcher>>,
    /// The address of the object `__new__` read the documents from (0 for
    /// a catalogue made otherwise): an iterator it consumed is the same
    /// object a subclass may pass up again, and cannot be read twice.
    made_from: usize,
}

// The documents a host gave (its own objects, which may refer back to the
// catalogue) and the fallback matcher. Frozen: nothing to clear; a cycle is
// broken by the host objects' own clear, as a tuple's is.
crate::gc::gc_class!(PyAnalyzedCatalogue {
    traverse: [documents, fallback]
});

impl PyAnalyzedCatalogue {
    /// A catalogue over `documents`, the objects given kept in name order.
    pub(crate) fn build(
        py: Python<'_>,
        documents: Vec<(ToolDocument, Py<PyAny>)>,
    ) -> PyResult<Self> {
        let mut documents = documents;
        documents.sort_by(|left, right| left.0.name.cmp(&right.0.name));
        let objects: Vec<Py<PyAny>> = documents
            .iter()
            .map(|(_, object)| object.clone_ref(py))
            .collect();
        let inner = Arc::new(core::AnalyzedCatalogue::new(
            documents.into_iter().map(|(document, _)| document),
        ));
        let given = TracedCell::new();
        let _ = given.set(PyTuple::new(py, objects)?.unbind());
        Ok(Self {
            inner,
            documents: given,
            fallback: TracedCell::new(),
            made_from: 0,
        })
    }

    /// The Python face of a catalogue the crate built.
    pub(crate) fn of(inner: Arc<core::AnalyzedCatalogue>) -> Self {
        Self {
            inner,
            documents: TracedCell::new(),
            fallback: TracedCell::new(),
            made_from: 0,
        }
    }

    fn documents_tuple(&self, py: Python<'_>) -> PyResult<Py<PyTuple>> {
        let made = self.documents.get_or_try_init(|| {
            let made = self
                .inner
                .documents()
                .iter()
                .map(|document| py_document(py, document))
                .collect::<PyResult<Vec<_>>>()?;
            PyResult::Ok(PyTuple::new(py, made)?.unbind())
        })?;
        Ok(made.clone_ref(py))
    }
}

#[pymethods]
impl PyAnalyzedCatalogue {
    /// The state is made by `__new__`; this is what a subclass's
    /// `super().__init__(...)` reaches, with the arguments its `__init__` got.
    /// Documents other than the ones the catalogue was made from are refused
    /// (see the module notes).
    #[pyo3(signature = (*args, **kwargs))]
    fn __init__(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        if slf.get_type().is(slf.py().get_type::<Self>()) {
            return Ok(());
        }
        let Some(documents) = init_argument(args, kwargs, 0, "documents")? else {
            return Err(refuse_other_arguments(
                slf.as_any(),
                "AnalyzedCatalogue",
                "no documents",
            ));
        };
        let this = slf.get();
        let same_object = documents.as_ptr() as usize == this.made_from;
        // An iterator `__new__` consumed cannot have changed since.
        if same_object && documents.try_iter()?.is(&documents) {
            return Ok(());
        }
        let mut given = documents
            .try_iter()?
            .map(|document| document_of(&document?))
            .collect::<PyResult<Vec<_>>>()?;
        given.sort_by(|left, right| left.name.cmp(&right.name));
        if given != this.inner.documents() {
            return Err(refuse_other_arguments(
                slf.as_any(),
                "AnalyzedCatalogue",
                "documents",
            ));
        }
        Ok(())
    }

    #[new]
    fn new(py: Python<'_>, documents: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut given = Vec::new();
        for document in documents.try_iter()? {
            let document = document?;
            given.push((document_of(&document)?, document.unbind()));
        }
        let mut built = Self::build(py, given)?;
        built.made_from = documents.as_ptr() as usize;
        Ok(built)
    }

    #[getter]
    fn documents(&self, py: Python<'_>) -> PyResult<Py<PyTuple>> {
        self.documents_tuple(py)
    }

    #[getter]
    fn names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.names())
    }

    #[getter]
    fn field_lengths<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        let items = self
            .inner
            .field_lengths()
            .iter()
            .map(|lengths| PyTuple::new(py, lengths))
            .collect::<PyResult<Vec<_>>>()?;
        PyList::new(py, items)
    }

    #[getter]
    fn average_lengths<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.average_lengths())
    }

    #[getter]
    fn postings<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let postings = PyDict::new(py);
        let mut terms: Vec<&String> = self.inner.postings().keys().collect();
        terms.sort();
        for term in terms {
            let items = self.inner.postings()[term]
                .iter()
                .map(|(position, frequencies)| Ok((*position, PyTuple::new(py, frequencies)?)))
                .collect::<PyResult<Vec<_>>>()?;
            postings.set_item(term, PyList::new(py, items)?)?;
        }
        Ok(postings)
    }

    /// The fallback matcher, once one was built.
    #[getter]
    fn _fallback(slf: &Bound<'_, Self>) -> PyResult<Option<Py<PyFallbackMatcher>>> {
        let py = slf.py();
        let this = slf.get();
        if let Some(found) = this.fallback.get() {
            return Ok(Some(found.clone_ref(py)));
        }
        if this.inner.fallback_matcher().is_none() {
            return Ok(None);
        }
        let made = this.fallback.get_or_try_init(|| {
            Py::new(
                py,
                PyFallbackMatcher {
                    source: Matcher::Catalogue(this.inner.clone()),
                },
            )
        })?;
        Ok(Some(made.clone_ref(py)))
    }

    /// Stems of ``query``'s content words, repeats kept, in query order.
    fn query_terms(&self, query: &str) -> Vec<String> {
        self.inner.query_terms(query)
    }

    #[pyo3(signature = (query, limit, allowed=None))]
    fn fallback(
        &self,
        query: &str,
        limit: i64,
        allowed: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<String>> {
        Ok(self
            .inner
            .fallback(query, limit, allowed_of(allowed)?.as_ref()))
    }
}

/// A catalogue scored under one `RetrievalSettings`, ready to query.
#[pyclass(
    frozen,
    subclass,
    name = "ToolIndex",
    module = "protocore.runtime.tool_retrieval"
)]
pub(crate) struct PyToolIndex {
    pub(crate) inner: Arc<core::ToolIndex>,
    catalogue: Py<PyAnalyzedCatalogue>,
    settings: Py<PyAny>,
    lexicon: Option<Py<PyLexicon>>,
}

crate::gc::gc_class!(PyToolIndex {
    traverse: [catalogue, settings, lexicon]
});

impl PyToolIndex {
    pub(crate) fn wrap(
        py: Python<'_>,
        inner: Arc<core::ToolIndex>,
        catalogue: Py<PyAnalyzedCatalogue>,
        settings: Py<PyAny>,
        lexicon: Option<Py<PyLexicon>>,
    ) -> Self {
        let lexicon = lexicon
            .filter(|_| inner.lexicon().is_some())
            .map(|lexicon| lexicon.clone_ref(py));
        Self {
            inner,
            catalogue,
            settings,
            lexicon,
        }
    }
}

#[pymethods]
impl PyToolIndex {
    /// The state is made by `__new__`; this is what a subclass's
    /// `super().__init__(...)` reaches, with the arguments its `__init__` got.
    /// A catalogue, settings or lexicon other than the ones the index was
    /// made from are refused (see the module notes).
    #[pyo3(signature = (*args, **kwargs))]
    fn __init__(
        slf: &Bound<'_, Self>,
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        if slf.get_type().is(slf.py().get_type::<Self>()) {
            return Ok(());
        }
        let this = slf.get();
        let refuse = |what: &str| Err(refuse_other_arguments(slf.as_any(), "ToolIndex", what));
        let catalogue = init_argument(args, kwargs, 0, "catalogue")?;
        let same_catalogue = catalogue.as_ref().is_some_and(|given| {
            given
                .cast::<PyAnalyzedCatalogue>()
                .is_ok_and(|given| Arc::ptr_eq(&given.get().inner, this.inner.catalogue()))
        });
        if !same_catalogue {
            return refuse("a catalogue");
        }
        let same_settings = match init_argument(args, kwargs, 1, "settings")? {
            Some(given) => settings_of(&given).is_ok_and(|given| given == *this.inner.settings()),
            None => false,
        };
        if !same_settings {
            return refuse("settings");
        }
        // The index keeps no lexicon under a zero lexicon weight, whichever
        // it was given.
        let given = init_argument(args, kwargs, 2, "lexicon")?.filter(|given| !given.is_none());
        let same_lexicon = match (this.inner.lexicon(), given) {
            (None, None) => true,
            (None, Some(_)) => this.inner.settings().lexicon_weight <= 0.0,
            (Some(_), None) => false,
            (Some(held), Some(given)) => given
                .cast::<PyLexicon>()
                .is_ok_and(|given| Arc::ptr_eq(&given.get().inner, held)),
        };
        if !same_lexicon {
            return refuse("a lexicon");
        }
        Ok(())
    }

    #[new]
    fn new(
        py: Python<'_>,
        catalogue: Bound<'_, PyAnalyzedCatalogue>,
        settings: Bound<'_, PyAny>,
        lexicon: Option<Bound<'_, PyLexicon>>,
    ) -> PyResult<Self> {
        let rust_settings = settings_of(&settings)?;
        let inner = Arc::new(core::ToolIndex::new(
            catalogue.get().inner.clone(),
            rust_settings,
            lexicon.as_ref().map(|lexicon| lexicon.get().inner.clone()),
        ));
        Ok(Self::wrap(
            py,
            inner,
            catalogue.unbind(),
            settings.unbind(),
            lexicon.map(Bound::unbind),
        ))
    }

    #[getter]
    fn names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.inner.names())
    }

    #[getter]
    fn documents(&self, py: Python<'_>) -> PyResult<Py<PyTuple>> {
        self.catalogue.get().documents_tuple(py)
    }

    #[getter]
    fn _catalogue(&self, py: Python<'_>) -> Py<PyAnalyzedCatalogue> {
        self.catalogue.clone_ref(py)
    }

    #[getter]
    fn _settings(&self, py: Python<'_>) -> Py<PyAny> {
        self.settings.clone_ref(py)
    }

    #[getter]
    fn _lexicon(&self, py: Python<'_>) -> Option<Py<PyLexicon>> {
        self.lexicon.as_ref().map(|lexicon| lexicon.clone_ref(py))
    }

    #[getter]
    fn _idf<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let idf = PyDict::new(py);
        for (term, value) in self.inner.idf() {
            idf.set_item(term, value)?;
        }
        Ok(idf)
    }

    #[getter]
    fn _contributions<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let contributions = PyDict::new(py);
        for (term, postings) in self.inner.contributions() {
            contributions.set_item(term, PyTuple::new(py, postings.iter().copied())?)?;
        }
        Ok(contributions)
    }

    /// The query as term -> weight, expansion included.
    fn weighted_query<'py>(&self, py: Python<'py>, query: &str) -> PyResult<Bound<'py, PyDict>> {
        let weights = PyDict::new(py);
        for (term, weight) in self.inner.weighted_query(query) {
            weights.set_item(term, weight)?;
        }
        Ok(weights)
    }

    fn _effective_idf(&self, term: &str) -> f64 {
        self.inner.effective_idf(term)
    }

    /// Document position -> BM25F score, for documents that score at all.
    fn scores<'py>(&self, py: Python<'py>, query: &str) -> PyResult<Bound<'py, PyDict>> {
        let totals = PyDict::new(py);
        for (position, score) in self.inner.scores(query) {
            totals.set_item(position, score)?;
        }
        Ok(totals)
    }

    /// Names of the best ``limit`` scoring tools, best first; ties by name.
    #[pyo3(signature = (query, limit, allowed=None))]
    fn rank(
        &self,
        query: &str,
        limit: i64,
        allowed: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<String>> {
        Ok(self.inner.rank(query, limit, allowed_of(allowed)?.as_ref()))
    }

    #[pyo3(signature = (query, limit, allowed=None))]
    fn fallback(
        &self,
        query: &str,
        limit: i64,
        allowed: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<String>> {
        Ok(self
            .inner
            .fallback(query, limit, allowed_of(allowed)?.as_ref()))
    }
}

enum Matcher {
    /// The matcher a catalogue built and keeps.
    Catalogue(Arc<core::AnalyzedCatalogue>),
    Own(core::FallbackMatcher),
}

/// Loose token overlap, for queries the main ranking scores nothing for.
#[pyclass(
    frozen,
    name = "_FallbackMatcher",
    module = "protocore.runtime.tool_retrieval"
)]
struct PyFallbackMatcher {
    source: Matcher,
}

impl PyFallbackMatcher {
    fn matcher(&self) -> &core::FallbackMatcher {
        match &self.source {
            Matcher::Catalogue(catalogue) => catalogue
                .fallback_matcher()
                .expect("built before it is wrapped"),
            Matcher::Own(matcher) => matcher,
        }
    }
}

#[pymethods]
impl PyFallbackMatcher {
    #[new]
    fn new(documents: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut made = Vec::new();
        for document in documents.try_iter()? {
            made.push(document_of(&document?)?);
        }
        Ok(Self {
            source: Matcher::Own(core::FallbackMatcher::new(&made)),
        })
    }

    #[pyo3(name = "match")]
    fn match_query(
        &self,
        query: &str,
        limit: i64,
        allowed: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Vec<String>> {
        Ok(self
            .matcher()
            .match_query(query, limit, allowed_of(allowed)?.as_ref()))
    }

    #[getter]
    fn _names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(py, self.matcher().names())
    }

    #[getter]
    fn _word_documents<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let words = PyDict::new(py);
        for (word, positions) in self.matcher().word_documents() {
            words.set_item(word, PySet::new(py, positions)?)?;
        }
        Ok(words)
    }
}

pub(super) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let ns = namespace::module(m, MODULE)?;
    ns.add("BUNDLED_LEXICON_RESOURCE", core::BUNDLED_LEXICON_RESOURCE)?;
    ns.add(
        "_ANALYZED_DOCUMENT_CACHE_SIZE",
        core::ANALYZED_DOCUMENT_CACHE_SIZE,
    )?;
    ns.add("_STEM_CACHE_SIZE", core::STEM_CACHE_SIZE)?;
    ns.add("_MAX_QUERY_TERMS", core::MAX_QUERY_TERMS)?;
    ns.add("_MIN_LEXICON_WORD_LENGTH", core::MIN_LEXICON_WORD_LENGTH)?;
    ns.add("_VERB_PREFIXES", PyTuple::new(py, core::VERB_PREFIXES)?)?;
    ns.add(
        "_MIN_UNPREFIXED_STEM_LENGTH",
        core::MIN_UNPREFIXED_STEM_LENGTH,
    )?;
    let rules = core::IMPERATIVE_RULES
        .iter()
        .map(|(ending, replacements)| Ok((*ending, PyTuple::new(py, *replacements)?)))
        .collect::<PyResult<Vec<_>>>()?;
    ns.add("_IMPERATIVE_RULES", PyTuple::new(py, rules)?)?;
    ns.add(
        "_FALLBACK_MIN_TOKEN_LENGTH",
        core::FALLBACK_MIN_TOKEN_LENGTH,
    )?;
    ns.add(
        "_FALLBACK_MIN_PREFIX_LENGTH",
        core::FALLBACK_MIN_PREFIX_LENGTH,
    )?;
    ns.add("_FIELD_COUNT", core::FIELD_COUNT)?;
    ns.add("_SENTENCE_END", compile(py, core::patterns::SENTENCE_END)?)?;
    ns.add("_NEVER_FINAL", PyFrozenSet::new(py, core::NEVER_FINAL)?)?;
    ns.add(
        "_FINAL_BEFORE_CAPITAL",
        PyFrozenSet::new(py, core::FINAL_BEFORE_CAPITAL)?,
    )?;
    ns.add("_LAST_WORD", compile(py, core::patterns::LAST_WORD)?)?;
    ns.add("_WORD", compile(py, core::patterns::WORD)?)?;
    ns.add_class::<PyLexicon>()?;
    install_from_translations(py, &ns)?;
    ns.add_class::<PyAnalyzedCatalogue>()?;
    ns.add_class::<PyToolIndex>()?;
    ns.add_class::<PyFallbackMatcher>()?;
    ns.add("_AnalyzedDocument", analyzed_document_class(py)?)?;
    ns.add(
        "_analyze_document",
        PyCached {
            kind: Cached::AnalyzeDocument,
        },
    )?;
    ns.add("_stem", PyCached { kind: Cached::Stem })?;
    ns.add(
        "_bundled_lexicon",
        PyCached {
            kind: Cached::BundledLexicon,
        },
    )?;
    for function in [
        wrap_pyfunction!(split_summary, &ns)?,
        wrap_pyfunction!(tool_line, &ns)?,
        wrap_pyfunction!(parameter_text, &ns)?,
        wrap_pyfunction!(_imperatives, &ns)?,
        wrap_pyfunction!(_shares_long_prefix, &ns)?,
        wrap_pyfunction!(_analyze_field, &ns)?,
        wrap_pyfunction!(normalized_fallback_match, &ns)?,
    ] {
        add_function(&ns, MODULE, function)?;
    }
    Ok(())
}
