// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `protocore.providers.context_window` over
//! `protocore::providers::context_window`.
//!
//! The decisions, the patterns, the refusal phrasings and the resolver's
//! caches are the crate's. Listings and catalogues stay the host's objects:
//! the walk over a listing reads them where they are, so `listing_rows` and
//! `find_entry` hand back the very rows passed in. `FoundWindow`,
//! `ResolvedWindow` (field-only dataclasses) and `WindowSource` are the
//! facade's copies of the pin; the binding builds them by their class.
//! `resolve` is a native coroutine that waits for the model's
//! `asyncio.Lock` and awaits the host's probe by delegating to it.

use std::collections::HashMap;

use indexmap::IndexMap;
use protocore::exec::lock::{Level, LevelLock};
use protocore::providers::context_window::{
    self as core, Candidate, FoundWindow, ResolvedWindow, ResolverState, WindowCatalogue,
    WindowTable,
};
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyFloat, PyInt, PyList, PyString, PyTuple, PyType};

use super::support::{Delegated, delegate};
use crate::bind::adapters::asyncdef::{AsyncMethod, Kind};
use crate::bind::leaves::coro::{Body, Input, NativeCoroutine, Step};
use crate::bind::leaves::facade_attr;
use crate::surface::namespace;

const MODULE: &str = "protocore.providers.context_window";

/// A Python value as `plausible_window` types it.
fn candidate(value: &Bound<'_, PyAny>) -> PyResult<Candidate> {
    if value.is_instance_of::<PyBool>() {
        return Ok(Candidate::Bool);
    }
    if value.is_instance_of::<PyInt>() {
        return Ok(match value.extract::<i128>() {
            Ok(n) => Candidate::Int(n),
            Err(_) => Candidate::HugeInt,
        });
    }
    if value.is_instance_of::<PyFloat>() {
        return Ok(Candidate::Float(value.extract()?));
    }
    if value.is_instance_of::<PyString>() {
        let stripped = value.call_method0("strip")?;
        if stripped.call_method0("isdigit")?.is_truthy()? {
            // `int()` reads every decimal digit; a superscript passes
            // `isdigit` and raises there, as in the reference.
            let number = value.py().get_type::<PyInt>().call1((&stripped,))?;
            return Ok(Candidate::DigitText(number.extract::<i128>().ok()));
        }
    }
    Ok(Candidate::Other)
}

fn plausible(value: &Bound<'_, PyAny>) -> PyResult<Option<i64>> {
    Ok(core::plausible_window(&candidate(value)?))
}

#[pyfunction]
fn plausible_window(value: &Bound<'_, PyAny>) -> PyResult<Option<i64>> {
    plausible(value)
}

#[pyfunction]
fn stated_window(text: Option<&Bound<'_, PyAny>>) -> PyResult<Option<i64>> {
    let text = match text {
        Some(text) if text.is_truthy()? => text.extract::<String>()?,
        _ => String::new(),
    };
    Ok(core::stated_window(&text))
}

/// `node.get(key) if isinstance(node, dict) else None`.
fn dict_get<'py>(node: &Bound<'py, PyAny>, key: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    match node.cast::<PyDict>() {
        Ok(dict) => dict.get_item(key),
        Err(_) => Ok(None),
    }
}

#[pyfunction]
fn window_from_entry(entry: &Bound<'_, PyAny>) -> PyResult<Option<i64>> {
    if !entry.is_instance_of::<PyDict>() {
        return Ok(None);
    }
    let py = entry.py();
    for path in core::ENTRY_FIELDS {
        let mut node = Some(entry.clone());
        for key in path {
            node = match node {
                Some(found) => dict_get(&found, key)?,
                None => None,
            };
        }
        let node = node.unwrap_or_else(|| py.None().into_bound(py));
        if let Some(tokens) = plausible(&node)? {
            return Ok(Some(tokens));
        }
    }
    Ok(None)
}

#[pyfunction]
fn listing_rows<'py>(payload: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyList>> {
    let py = payload.py();
    let rows: Option<Bound<'py, PyAny>> = if payload.is_instance_of::<PyList>() {
        Some(payload.clone())
    } else if let Ok(dict) = payload.cast::<PyDict>() {
        match dict.get_item("data")? {
            Some(data) if data.is_instance_of::<PyList>() => Some(data),
            _ => dict.get_item("models")?,
        }
    } else {
        None
    };
    let out = PyList::empty(py);
    if let Some(rows) = rows
        && rows.is_truthy()?
    {
        for row in rows.try_iter()? {
            let row = row?;
            if row.is_instance_of::<PyDict>() {
                out.append(row)?;
            }
        }
    }
    Ok(out)
}

#[pyfunction]
fn entry_id(entry: &Bound<'_, PyAny>) -> PyResult<String> {
    let mut raw: Option<Bound<'_, PyAny>> = None;
    for key in ["id", "slug", "model", "name"] {
        let value = entry.call_method1("get", (key,))?;
        if value.is_truthy()? {
            raw = Some(value);
            break;
        }
    }
    let text = match raw {
        Some(raw) => raw.str()?.to_string(),
        None => String::new(),
    };
    let stripped = core::py_strip(&text);
    Ok(stripped
        .strip_prefix("models/")
        .unwrap_or(stripped)
        .to_owned())
}

#[pyfunction]
fn find_entry<'py>(rows: &Bound<'py, PyAny>, model: &str) -> PyResult<Option<Bound<'py, PyAny>>> {
    let stripped = core::py_strip(model);
    let wanted = stripped.strip_prefix("models/").unwrap_or(stripped);
    let mut by_id: IndexMap<String, Bound<'py, PyAny>> = IndexMap::new();
    for row in rows.try_iter()? {
        let row = row?;
        by_id.insert(entry_id(&row)?, row);
    }
    if let Some(row) = by_id.get(wanted) {
        return Ok(Some(row.clone()));
    }
    let lowered = wanted.to_lowercase();
    let bare = core::last_segment(&lowered);
    for (key, row) in &by_id {
        let key = key.to_lowercase();
        if key == lowered || core::last_segment(&key) == bare {
            return Ok(Some(row.clone()));
        }
    }
    Ok(None)
}

#[pyfunction]
fn normalized_model(model: &str) -> String {
    core::normalized_model(model)
}

/// `windows_from_catalogue(catalogue)` as the crate's counts.
fn catalogue_windows(catalogue: &Bound<'_, PyAny>) -> PyResult<IndexMap<String, i64>> {
    let py = catalogue.py();
    let mut seen: IndexMap<String, IndexMap<i64, usize>> = IndexMap::new();
    for provider in catalogue.call_method0("values")?.try_iter()? {
        let provider = provider?;
        let Some(models) = dict_get(&provider, "models")? else {
            continue;
        };
        let Ok(models) = models.cast::<PyDict>() else {
            continue;
        };
        for (model_id, model) in models.iter() {
            let tokens = match model.cast::<PyDict>() {
                Ok(model) => {
                    let entry = PyDict::new(py);
                    entry.set_item(
                        "limit",
                        model
                            .get_item("limit")?
                            .unwrap_or_else(|| py.None().into_bound(py)),
                    )?;
                    window_from_entry(entry.as_any())?
                }
                Err(_) => None,
            };
            let Some(tokens) = tokens else {
                continue;
            };
            for key in core::catalogue_keys(&model_id.str()?.to_string()) {
                *seen.entry(key).or_default().entry(tokens).or_default() += 1;
            }
        }
    }
    Ok(core::most_common(seen))
}

#[pyfunction]
fn windows_from_catalogue<'py>(catalogue: &Bound<'py, PyAny>) -> PyResult<Bound<'py, PyDict>> {
    let out = PyDict::new(catalogue.py());
    for (key, tokens) in catalogue_windows(catalogue)? {
        out.set_item(key, tokens)?;
    }
    Ok(out)
}

/// `WindowTable(patterns)`.
#[pyclass(
    module = "protocore.providers.context_window",
    name = "WindowTable",
    subclass
)]
pub(crate) struct PyWindowTable {
    table: WindowTable,
}

#[pymethods]
impl PyWindowTable {
    #[new]
    fn new(patterns: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut rows = Vec::new();
        for item in patterns.call_method0("items")?.try_iter()? {
            let (key, value): (Bound<'_, PyAny>, Bound<'_, PyAny>) = item?.extract()?;
            rows.push((key.str()?.to_string(), plausible(&value)?));
        }
        Ok(Self {
            table: WindowTable::new(rows),
        })
    }

    #[classmethod]
    fn from_toml<'py>(
        cls: &Bound<'py, PyType>,
        path: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let handle = path.call_method1("open", ("rb",))?;
        let loaded = py.import("tomllib")?.call_method1("load", (&handle,));
        handle.call_method0("close")?;
        let windows = dict_get(&loaded?, "windows")?;
        match windows {
            Some(windows) if windows.is_instance_of::<PyDict>() => cls.call1((windows,)),
            _ => cls.call1((PyDict::new(py),)),
        }
    }

    #[getter]
    fn _rows<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            self.table
                .rows()
                .map(|(k, t)| (k.to_owned(), t))
                .collect::<Vec<_>>(),
        )
    }

    fn lookup(&self, model: &str) -> Option<i64> {
        self.table.lookup(model)
    }
}

/// `WindowCatalogue(windows)`.
#[pyclass(
    module = "protocore.providers.context_window",
    name = "WindowCatalogue",
    subclass
)]
pub(crate) struct PyWindowCatalogue {
    catalogue: WindowCatalogue,
    windows: Vec<(String, i64)>,
}

#[pymethods]
impl PyWindowCatalogue {
    #[new]
    fn new(windows: &Bound<'_, PyAny>) -> PyResult<Self> {
        let mut rows = Vec::new();
        for item in windows.call_method0("items")?.try_iter()? {
            let (key, value): (Bound<'_, PyAny>, i64) = item?.extract()?;
            rows.push((key.str()?.to_string().to_lowercase(), value));
        }
        Ok(Self {
            catalogue: WindowCatalogue::new(rows.clone()),
            windows: rows,
        })
    }

    #[classmethod]
    fn from_mapping<'py>(
        cls: &Bound<'py, PyType>,
        catalogue: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        cls.call1((windows_from_catalogue(catalogue)?,))
    }

    #[classmethod]
    fn from_file<'py>(
        cls: &Bound<'py, PyType>,
        path: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let py = cls.py();
        let kwargs = PyDict::new(py);
        kwargs.set_item("encoding", "utf-8")?;
        let text = path.call_method("read_text", (), Some(&kwargs))?;
        let data = py.import("json")?.call_method1("loads", (text,))?;
        if data.is_instance_of::<PyDict>() {
            cls.call_method1("from_mapping", (data,))
        } else {
            cls.call_method1("from_mapping", (PyDict::new(py),))
        }
    }

    #[getter]
    fn _windows<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (key, tokens) in &self.windows {
            out.set_item(key, tokens)?;
        }
        Ok(out)
    }

    fn lookup(&self, model: &str) -> Option<i64> {
        self.catalogue.lookup(model)
    }
}

fn source_of(py: Python<'_>, source: core::WindowSource) -> PyResult<Bound<'_, PyAny>> {
    facade_attr(py, MODULE, "WindowSource")?.getattr(source.as_str())
}

fn resolved_to_py(py: Python<'_>, resolved: Option<ResolvedWindow>) -> PyResult<Py<PyAny>> {
    let Some(resolved) = resolved else {
        return Ok(py.None());
    };
    let class = facade_attr(py, MODULE, "ResolvedWindow")?;
    Ok(class
        .call1((
            resolved.tokens,
            source_of(py, resolved.source)?,
            resolved.detail,
        ))?
        .unbind())
}

fn found_of(found: &Bound<'_, PyAny>) -> PyResult<FoundWindow> {
    Ok(FoundWindow {
        tokens: found.getattr("tokens")?.extract()?,
        detail: found.getattr("detail")?.extract()?,
    })
}

fn optional_int(value: Option<Bound<'_, PyAny>>) -> PyResult<Option<i64>> {
    match value {
        Some(value) if !value.is_none() => value.extract().map(Some),
        _ => Ok(None),
    }
}

#[pyfunction]
#[pyo3(signature = (*, provider, catalogue, table, refused))]
fn decide(
    py: Python<'_>,
    provider: Option<Bound<'_, PyAny>>,
    catalogue: Option<Bound<'_, PyAny>>,
    table: Option<Bound<'_, PyAny>>,
    refused: Option<Bound<'_, PyAny>>,
) -> PyResult<Py<PyAny>> {
    let found = match provider {
        Some(found) if !found.is_none() => Some(found_of(&found)?),
        _ => None,
    };
    let resolved = core::decide(
        found.as_ref(),
        optional_int(catalogue)?,
        optional_int(table)?,
        optional_int(refused)?,
    );
    resolved_to_py(py, resolved)
}

/// `ContextWindowResolver`.
#[pyclass(
    module = "protocore.providers.context_window",
    name = "ContextWindowResolver",
    frozen,
    subclass,
    dict,
    weakref
)]
pub(crate) struct PyContextWindowResolver {
    state: LevelLock<ResolverState>,
    probe: Option<Py<PyAny>>,
    catalogue: Py<PyAny>,
    table: Py<PyAny>,
    clock: Py<PyAny>,
    locks: LevelLock<HashMap<String, Py<PyAny>>>,
}

crate::gc::gc_class!(PyContextWindowResolver {
    traverse: [probe, catalogue, table, clock, locks]
});

impl PyContextWindowResolver {
    fn now(&self, py: Python<'_>) -> PyResult<f64> {
        self.clock.bind(py).call0()?.extract()
    }

    fn lock_for<'py>(&self, py: Python<'py>, model: &str) -> PyResult<Bound<'py, PyAny>> {
        let held = self
            .locks
            .with(|locks| locks.get(model).map(|l| l.clone_ref(py)));
        if let Some(lock) = held {
            return Ok(lock.into_bound(py));
        }
        let lock = py.import("asyncio")?.getattr("Lock")?.call0()?;
        let made = lock.clone().unbind();
        let kept = self
            .locks
            .with(|locks| locks.entry(model.to_owned()).or_insert(made).clone_ref(py));
        Ok(kept.into_bound(py))
    }

    fn remember(&self, py: Python<'_>, model: &str, tokens: i64) -> PyResult<()> {
        let replaced = self
            .state
            .with(|state| state.remember_refusal(model, tokens));
        if replaced {
            facade_attr(py, MODULE, "_logger")?.call_method1(
                "info",
                (
                    "context window of %s learned from a refusal: %d tokens",
                    model,
                    tokens,
                ),
            )?;
        }
        Ok(())
    }

    fn known_of(&self, model: &str) -> Option<i64> {
        self.state.with(|state| state.known(model))
    }
}

#[pymethods]
impl PyContextWindowResolver {
    /// `object.__setattr__`, except a private step or state of the pin's
    /// resolver that the native one never reads: the write is
    /// `UnbuiltError` (`surface/unbuilt/overrides.rs`), not a value nothing
    /// reads. Native, so an assignment costs no Python frame. The class's
    /// `__setattr__` once the refusals are installed
    /// (`overrides::install_refusing_setattr`), a method rather than the
    /// slot, so `object.__setattr__` on an object of a subclass is the
    /// generic write on every interpreter, as on the pin.
    #[pyo3(name = "__protocore_refusing_setattr__")]
    fn refusing_setattr(
        slf: &Bound<'_, Self>,
        name: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        if let Ok(text) = name.extract::<&str>() {
            crate::surface::unbuilt::overrides::refuse_assignment(
                slf.as_any(),
                "protocore.providers.context_window",
                "ContextWindowResolver",
                text,
            )?;
        }
        crate::rt::pyobj::generic_setattr(slf.as_any(), name, Some(value))
    }

    #[new]
    #[pyo3(signature = (*, probe = None, catalogue = None, table = None, ttl_seconds = core::DEFAULT_TTL_SECONDS, miss_ttl_seconds = core::DEFAULT_MISS_TTL_SECONDS, clock = None))]
    fn new(
        py: Python<'_>,
        probe: Option<Py<PyAny>>,
        catalogue: Option<Bound<'_, PyAny>>,
        table: Option<Bound<'_, PyAny>>,
        ttl_seconds: f64,
        miss_ttl_seconds: f64,
        clock: Option<Py<PyAny>>,
    ) -> PyResult<Self> {
        let native_catalogue = match &catalogue {
            Some(c) if !c.is_none() => {
                Some(c.cast::<PyWindowCatalogue>()?.borrow().catalogue.clone())
            }
            _ => None,
        };
        let native_table = match &table {
            Some(t) if !t.is_none() => Some(t.cast::<PyWindowTable>()?.borrow().table.clone()),
            _ => None,
        };
        let state = ResolverState::new(
            native_catalogue,
            native_table,
            ttl_seconds,
            miss_ttl_seconds,
        )
        .map_err(|error| PyValueError::new_err(error.to_string()))?;
        let clock = match clock {
            Some(clock) if !clock.is_none(py) => clock,
            _ => py.import("time")?.getattr("monotonic")?.unbind(),
        };
        let keep = |value: Option<Bound<'_, PyAny>>| value.map_or_else(|| py.None(), Bound::unbind);
        Ok(Self {
            state: LevelLock::new(Level::Cell, state),
            probe: probe.filter(|p| !p.is_none(py)),
            catalogue: keep(catalogue),
            table: keep(table),
            clock,
            locks: LevelLock::new(Level::Cell, HashMap::new()),
        })
    }

    #[getter]
    fn _catalogue(&self, py: Python<'_>) -> Py<PyAny> {
        self.catalogue.clone_ref(py)
    }

    #[getter]
    fn _table(&self, py: Python<'_>) -> Py<PyAny> {
        self.table.clone_ref(py)
    }

    fn known(&self, model: &str) -> Option<i64> {
        self.known_of(model)
    }

    fn rung_window(&self, rung: &Bound<'_, PyAny>) -> PyResult<Option<i64>> {
        Ok(self.known_of(&rung.getattr("model")?.extract::<String>()?))
    }

    fn learn_refusal(
        &self,
        py: Python<'_>,
        model: &str,
        text: Option<&Bound<'_, PyAny>>,
    ) -> PyResult<Option<i64>> {
        if let Some(tokens) = stated_window(text)? {
            self.remember(py, model, tokens)?;
        }
        Ok(self.known_of(model))
    }

    fn remember_refusal(&self, py: Python<'_>, model: &str, tokens: i64) -> PyResult<()> {
        self.remember(py, model, tokens)
    }

    fn learned<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (model, tokens) in self.state.with(|state| state.learned()) {
            out.set_item(model, tokens)?;
        }
        Ok(out)
    }

    fn forget(&self, model: &str) {
        self.state.with(|state| state.forget(model));
    }

    fn _decide(&self, py: Python<'_>, model: &str) -> PyResult<Py<PyAny>> {
        let resolved = self.state.with(|state| state.decide(model));
        resolved_to_py(py, resolved)
    }
}

/// Where `resolve` is.
enum Phase {
    Start,
    Locking(Py<PyAny>, Py<PyAny>),
    Probing(Py<PyAny>, Py<PyAny>),
    Done,
}

/// The body of `resolve(model)`.
struct Resolve {
    resolver: Py<PyContextWindowResolver>,
    model: String,
    phase: Phase,
}

impl Resolve {
    fn finish(
        &mut self,
        py: Python<'_>,
        lock: &Py<PyAny>,
        found: Option<FoundWindow>,
    ) -> PyResult<Step> {
        let resolver = self.resolver.get();
        let result = (|| {
            let now = resolver.now(py)?;
            let found = core::accept_probe(found);
            let resolved = resolver.state.with(|state| {
                state.store_probe(&self.model, found, now);
                state.decide(&self.model)
            });
            resolved_to_py(py, resolved)
        })();
        lock.bind(py).call_method0("release")?;
        result.map(Step::Return)
    }

    /// `_ask` refused or failed: log a failure, count it as a miss.
    fn missed(&self, py: Python<'_>, error: &PyErr) -> PyResult<()> {
        facade_attr(py, MODULE, "_logger")?.call_method1(
            "warning",
            (
                "asking for the context window of %s failed: %s",
                &self.model,
                error.value(py),
            ),
        )?;
        Ok(())
    }

    fn checked(&mut self, py: Python<'_>, lock: Py<PyAny>) -> PyResult<Step> {
        let resolver = self.resolver.get();
        let stale = match resolver.now(py) {
            Ok(now) => resolver
                .state
                .with(|state| state.needs_probe(&self.model, now)),
            Err(error) => {
                lock.bind(py).call_method0("release")?;
                return Err(error);
            }
        };
        if !stale {
            let resolved = resolver.state.with(|state| state.decide(&self.model));
            lock.bind(py).call_method0("release")?;
            return resolved_to_py(py, resolved).map(Step::Return);
        }
        let Some(probe) = &resolver.probe else {
            return self.finish(py, &lock, None);
        };
        let started = probe
            .bind(py)
            .call1((&self.model,))
            .and_then(|awaitable| awaitable.call_method0("__await__"));
        match started {
            Ok(iterator) => {
                self.phase = Phase::Probing(lock, iterator.unbind());
                self.resume(py, Input::Send(py.None().into_bound(py)))
            }
            Err(error) if crate::surface::unbuilt::caught_by_except_exception(py, &error) => {
                self.missed(py, &error)?;
                self.finish(py, &lock, None)
            }
            Err(error) => {
                lock.bind(py).call_method0("release")?;
                Err(error)
            }
        }
    }

    fn resume(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Start => {
                if let Input::Throw(error) = input {
                    return Err(error);
                }
                let lock = self.resolver.get().lock_for(py, &self.model)?;
                let iterator = lock.call_method0("acquire")?.call_method0("__await__")?;
                self.phase = Phase::Locking(lock.unbind(), iterator.unbind());
                self.resume(py, Input::Send(py.None().into_bound(py)))
            }
            Phase::Locking(lock, iterator) => match delegate(py, &iterator, input)? {
                Delegated::Yield(value) => {
                    self.phase = Phase::Locking(lock, iterator);
                    Ok(Step::Yield(value))
                }
                Delegated::Return(_) => self.checked(py, lock),
            },
            Phase::Probing(lock, iterator) => match delegate(py, &iterator, input) {
                Ok(Delegated::Yield(value)) => {
                    self.phase = Phase::Probing(lock, iterator);
                    Ok(Step::Yield(value))
                }
                Ok(Delegated::Return(found)) => {
                    let found = found.into_bound(py);
                    if found.is_none() {
                        return self.finish(py, &lock, None);
                    }
                    let tokens = found.getattr("tokens")?;
                    if plausible(&tokens)?.is_none() {
                        return self.finish(py, &lock, None);
                    }
                    match found_of(&found) {
                        Ok(found) => self.finish(py, &lock, Some(found)),
                        Err(error) => {
                            lock.bind(py).call_method0("release")?;
                            Err(error)
                        }
                    }
                }
                Err(error) if crate::surface::unbuilt::caught_by_except_exception(py, &error) => {
                    self.missed(py, &error)?;
                    self.finish(py, &lock, None)
                }
                Err(error) => {
                    lock.bind(py).call_method0("release")?;
                    Err(error)
                }
            },
            Phase::Done => Err(pyo3::exceptions::PyRuntimeError::new_err(
                "cannot reuse already awaited coroutine",
            )),
        }
    }
}

impl Body for Resolve {
    fn step(&mut self, py: Python<'_>, input: Input<'_>) -> PyResult<Step> {
        self.resume(py, input)
    }

    fn close(&mut self, py: Python<'_>) -> PyResult<()> {
        match std::mem::replace(&mut self.phase, Phase::Done) {
            Phase::Start | Phase::Done => Ok(()),
            Phase::Locking(_, iterator) => iterator.bind(py).call_method0("close").map(|_| ()),
            Phase::Probing(lock, iterator) => {
                let closed = iterator.bind(py).call_method0("close");
                lock.bind(py).call_method0("release")?;
                closed.map(|_| ())
            }
        }
    }
}

fn resolve(instance: &Bound<'_, PyAny>, arguments: &Bound<'_, PyDict>) -> PyResult<Py<PyAny>> {
    let py = instance.py();
    let model: String = arguments
        .get_item("model")?
        .ok_or_else(|| pyo3::exceptions::PyTypeError::new_err("missing argument 'model'"))?
        .extract()?;
    let body = Resolve {
        resolver: instance.cast::<PyContextWindowResolver>()?.clone().unbind(),
        model,
        phase: Phase::Start,
    };
    Ok(NativeCoroutine::new(py, "ContextWindowResolver.resolve", body)?.into_any())
}

/// `observe_failure(observation)`: read only a refusal classified as a
/// context overflow, when it says how it was classified.
fn observe_failure(
    instance: &Bound<'_, PyAny>,
    arguments: &Bound<'_, PyDict>,
) -> PyResult<Py<PyAny>> {
    let py = instance.py();
    let resolver = instance.cast::<PyContextWindowResolver>()?.clone().unbind();
    let observation = arguments
        .get_item("observation")?
        .ok_or_else(|| pyo3::exceptions::PyTypeError::new_err("missing argument 'observation'"))?
        .unbind();
    let work = crate::bind::leaves::coro::Ready::new(move |py: Python<'_>| {
        let observation = observation.bind(py);
        let builtins = py.import("builtins")?;
        let failure = builtins.call_method1("getattr", (observation, "failure", py.None()))?;
        let reason = builtins.call_method1("getattr", (&failure, "reason", py.None()))?;
        if !failure.is_none() && reason.ne("context_overflow")? {
            return Ok(py.None());
        }
        let model: String = observation.getattr("model")?.extract()?;
        let body = observation.getattr("body")?;
        resolver.get().learn_refusal(py, &model, Some(&body))?;
        Ok(py.None())
    });
    Ok(NativeCoroutine::new(py, "ContextWindowResolver.observe_failure", work)?.into_any())
}

fn lazy(py: Python<'_>, name: &str) -> PyResult<Option<Py<PyAny>>> {
    Ok(match name {
        "_logger" => Some(
            py.import("protocore.logging_utils")?
                .call_method1("get_logger", (MODULE,))?
                .unbind(),
        ),
        // `_Cached` is the pin's slotted dataclass; the resolver keeps its
        // cache natively, so the class is only there to be named.
        "_Cached" => {
            let dataclasses = py.import("dataclasses")?;
            let kwargs = PyDict::new(py);
            kwargs.set_item("slots", true)?;
            kwargs.set_item("module", MODULE)?;
            let fields = PyList::new(
                py,
                [("found", "FoundWindow | None"), ("expires_at", "float")],
            )?;
            Some(
                dataclasses
                    .call_method("make_dataclass", ("_Cached", fields), Some(&kwargs))?
                    .unbind(),
            )
        }
        _ => None,
    })
}

fn compile<'py>(py: Python<'py>, pattern: &str) -> PyResult<Bound<'py, PyAny>> {
    let re = py.import("re")?;
    re.call_method1("compile", (pattern, re.getattr("IGNORECASE")?))
}

pub(crate) fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = m.py();
    let publish = |name: &str, value: Bound<'_, PyAny>| namespace::publish(m, MODULE, name, value);
    publish(
        "_SMALLEST_WINDOW",
        core::SMALLEST_WINDOW.into_pyobject(py)?.into_any(),
    )?;
    publish(
        "_LARGEST_WINDOW",
        core::LARGEST_WINDOW.into_pyobject(py)?.into_any(),
    )?;
    let patterns = core::STATED_WINDOW_PATTERNS
        .iter()
        .map(|p| compile(py, p))
        .collect::<PyResult<Vec<_>>>()?;
    publish("_STATED_WINDOW", PyTuple::new(py, patterns)?.into_any())?;
    let fields = core::ENTRY_FIELDS
        .iter()
        .map(|path| PyTuple::new(py, path.iter()))
        .collect::<PyResult<Vec<_>>>()?;
    publish("ENTRY_FIELDS", PyTuple::new(py, fields)?.into_any())?;
    publish(
        "plausible_window",
        wrap_pyfunction!(plausible_window, m)?.into_any(),
    )?;
    publish(
        "stated_window",
        wrap_pyfunction!(stated_window, m)?.into_any(),
    )?;
    publish(
        "window_from_entry",
        wrap_pyfunction!(window_from_entry, m)?.into_any(),
    )?;
    publish(
        "listing_rows",
        wrap_pyfunction!(listing_rows, m)?.into_any(),
    )?;
    publish("entry_id", wrap_pyfunction!(entry_id, m)?.into_any())?;
    publish("find_entry", wrap_pyfunction!(find_entry, m)?.into_any())?;
    publish(
        "normalized_model",
        wrap_pyfunction!(normalized_model, m)?.into_any(),
    )?;
    publish(
        "windows_from_catalogue",
        wrap_pyfunction!(windows_from_catalogue, m)?.into_any(),
    )?;
    publish("decide", wrap_pyfunction!(decide, m)?.into_any())?;
    publish("WindowTable", py.get_type::<PyWindowTable>().into_any())?;
    publish(
        "WindowCatalogue",
        py.get_type::<PyWindowCatalogue>().into_any(),
    )?;
    let resolver = py.get_type::<PyContextWindowResolver>();
    AsyncMethod::install(
        &resolver,
        "resolve",
        "self, model",
        Kind::Coroutine,
        resolve,
    )?;
    AsyncMethod::install(
        &resolver,
        "observe_failure",
        "self, observation",
        Kind::Coroutine,
        observe_failure,
    )?;
    publish("ContextWindowResolver", resolver.into_any())?;
    crate::bind::leaves::publish_lazy(m, MODULE, lazy)?;
    Ok(())
}
