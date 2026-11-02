// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

use pyo3::exceptions::{PyAssertionError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyAnyMethods, PyDict, PyFrozenSet, PyList, PyModule, PySet, PyTuple};

use protocore::runtime::read_dedup_cache::{
    self as dedup, DEFAULT_MAX_ENTRIES, DEFAULT_TTL_SECONDS, NO_CAPABILITY_SCOPE,
};

use crate::compat::register_submodule;

/// One recorded read: how big it was, and when it was recorded.
#[pyclass(
    subclass,
    name = "_ReadCacheEntry",
    module = "protocore.runtime.read_dedup_cache"
)]
#[derive(Clone)]
pub(crate) struct PyReadCacheEntry {
    #[pyo3(get, set)]
    size_bytes: i64,
    #[pyo3(get, set)]
    recorded_at: f64,
}

#[pymethods]
impl PyReadCacheEntry {
    #[new]
    #[pyo3(signature = (size_bytes, recorded_at))]
    fn new(size_bytes: i64, recorded_at: f64) -> Self {
        Self {
            size_bytes,
            recorded_at,
        }
    }

    fn __repr__(&self) -> String {
        format!(
            "_ReadCacheEntry(size_bytes={}, recorded_at={})",
            self.size_bytes, self.recorded_at
        )
    }
}

/// Read a capability fingerprint off the tuple a caller passed.
///
/// An absent one is the stated empty scope rather than a missing dimension, so
/// a call site that never learned about capabilities does not alias with one
/// whose scope happens to be empty.
fn fingerprint_parts(value: Option<&Bound<'_, PyAny>>) -> PyResult<(String, Vec<String>)> {
    let Some(value) = value else {
        return Ok((NO_CAPABILITY_SCOPE.to_string(), Vec::new()));
    };
    if value.is_none() {
        return Ok((NO_CAPABILITY_SCOPE.to_string(), Vec::new()));
    }
    let scope: String = value.get_item(0)?.extract()?;
    // Iterated rather than extracted: the capability set arrives as a
    // frozen set, and reading a set as a sequence is refused outright.
    let mut capabilities: Vec<String> = Vec::new();
    for item in value.get_item(1)?.try_iter()? {
        capabilities.push(item?.extract()?);
    }
    Ok((scope, capabilities))
}

/// A normalised capability identity for building a dedup key.
///
/// `agent_id` is taken for the clarity of the call site and deliberately left
/// out of the answer: the read cache keys on the actor separately, and folding
/// it in here would make two names for one boundary.
#[pyfunction]
#[pyo3(
    name = "make_capability_fingerprint",
    signature = (*, agent_id, permission_scope, capability_set)
)]
fn make_capability_fingerprint_py(
    py: Python<'_>,
    agent_id: Bound<'_, PyAny>,
    permission_scope: Bound<'_, PyAny>,
    capability_set: Bound<'_, PyAny>,
) -> PyResult<Py<PyTuple>> {
    let _ = agent_id;
    Ok(PyTuple::new(py, [permission_scope, capability_set])?.unbind())
}

/// Compose the dedup key as a single digest.
#[pyfunction]
#[pyo3(
    name = "make_dedup_key",
    signature = (
        *,
        tenant_id,
        session_id,
        agent_id = String::new(),
        workspace_id,
        path,
        range_signature,
        content_hash,
        capability_fingerprint,
    )
)]
#[allow(clippy::too_many_arguments)]
fn make_dedup_key_py(
    tenant_id: &str,
    session_id: &str,
    agent_id: String,
    workspace_id: &str,
    path: &str,
    range_signature: &str,
    content_hash: &str,
    capability_fingerprint: Bound<'_, PyAny>,
) -> PyResult<String> {
    let (scope, capabilities) = fingerprint_parts(Some(&capability_fingerprint))?;
    Ok(dedup::make_dedup_key(
        tenant_id,
        session_id,
        &agent_id,
        workspace_id,
        path,
        range_signature,
        content_hash,
        &scope,
        &capabilities,
    ))
}

/// Derive the store key, filling in the dimensions a caller left out.
#[pyfunction]
#[pyo3(
    name = "_build_cache_key",
    signature = (
        *,
        session_id,
        agent_id,
        path,
        range_signature,
        content_hash,
        tenant_id = String::new(),
        workspace_id = String::new(),
        capability_fingerprint = None,
    )
)]
#[allow(clippy::too_many_arguments)]
fn build_cache_key_py(
    session_id: &str,
    agent_id: &str,
    path: &str,
    range_signature: &str,
    content_hash: &str,
    tenant_id: String,
    workspace_id: String,
    capability_fingerprint: Option<Bound<'_, PyAny>>,
) -> PyResult<String> {
    let (scope, capabilities) = fingerprint_parts(capability_fingerprint.as_ref())?;
    Ok(dedup::make_dedup_key(
        &tenant_id,
        session_id,
        agent_id,
        &workspace_id,
        path,
        range_signature,
        content_hash,
        &scope,
        &capabilities,
    ))
}

/// Bounded per-agent read content-hash cache.
///
/// The store and both indexes are the caller's own containers rather than
/// native state, because they ARE the observable surface: a host reads them to
/// prove the secondary index stays bounded by the live store, and a test
/// substitutes an instrumented set to prove eviction touches exactly one of
/// them per evicted key. Native containers would answer those questions with
/// a copy, which is not an answer.
#[pyclass(
    subclass,
    name = "ReadDedupCache",
    module = "protocore.runtime.read_dedup_cache"
)]
pub(crate) struct PyReadDedupCache {
    #[pyo3(get, set)]
    _ttl_seconds: i64,
    #[pyo3(get, set)]
    _max_entries: i64,
    #[pyo3(get, set)]
    _store: Py<PyAny>,
    /// `(session, agent, path)` → the store keys currently held for that path.
    #[pyo3(get, set)]
    _path_index: Py<PyAny>,
    /// store key → the one index entry that holds it, so eviction reclaims it
    /// from exactly one value-set instead of scanning them all.
    #[pyo3(get, set)]
    _key_index: Py<PyAny>,
    #[pyo3(get, set)]
    _lock: Py<PyAny>,
}

fn monotonic(py: Python<'_>) -> PyResult<f64> {
    py.import("time")?.getattr("monotonic")?.call0()?.extract()
}

impl PyReadDedupCache {
    fn acquire(&self, py: Python<'_>) -> PyResult<()> {
        self._lock.bind(py).call_method0("acquire")?;
        Ok(())
    }

    fn release(&self, py: Python<'_>) {
        let _ = self._lock.bind(py).call_method0("release");
    }

    /// Remove a key from the store and both indexes. The caller holds the lock.
    ///
    /// The reverse index says which value-set holds the key, so exactly one is
    /// touched; an index entry whose set has emptied is pruned, or the
    /// secondary index would accumulate empty sets for the lifetime of the
    /// process.
    fn pop_locked(&self, py: Python<'_>, key: &str) -> PyResult<()> {
        let store = self._store.bind(py);
        store.call_method1("pop", (key, py.None()))?;
        let idx_key = self
            ._key_index
            .bind(py)
            .call_method1("pop", (key, py.None()))?;
        if idx_key.is_none() {
            return Ok(());
        }
        let path_index = self._path_index.bind(py);
        let key_set = path_index.call_method1("get", (&idx_key,))?;
        if key_set.is_none() {
            return Ok(());
        }
        key_set.call_method1("discard", (key,))?;
        if !key_set.is_truthy()? {
            path_index.del_item(&idx_key)?;
        }
        Ok(())
    }

    /// Drop the oldest entries. The caller holds the lock.
    fn evict_oldest_locked(&self, py: Python<'_>) -> PyResult<()> {
        let store = self._store.bind(py);
        let target_drop = dedup::evict_count(store.len()?);
        let mut ordered: Vec<(String, f64)> = Vec::with_capacity(store.len()?);
        for item in store.call_method0("items")?.try_iter()? {
            let pair = item?;
            let key: String = pair.get_item(0)?.extract()?;
            let recorded_at: f64 = pair.get_item(1)?.getattr("recorded_at")?.extract()?;
            ordered.push((key, recorded_at));
        }
        // A stable sort, so entries stamped at the same instant are dropped in
        // the order they were recorded rather than in an arbitrary one.
        ordered.sort_by(|a, b| a.1.total_cmp(&b.1));
        for (key, _) in ordered.into_iter().take(target_drop) {
            self.pop_locked(py, &key)?;
        }
        Ok(())
    }
}

#[pymethods]
impl PyReadDedupCache {
    #[new]
    #[pyo3(signature = (*, ttl_seconds = DEFAULT_TTL_SECONDS, max_entries = DEFAULT_MAX_ENTRIES))]
    fn new(py: Python<'_>, ttl_seconds: i64, max_entries: i64) -> PyResult<Self> {
        if ttl_seconds < 1 {
            return Err(PyValueError::new_err("ttl_seconds must be >= 1"));
        }
        if max_entries < 1 {
            return Err(PyValueError::new_err("max_entries must be >= 1"));
        }
        Ok(Self {
            _ttl_seconds: ttl_seconds,
            _max_entries: max_entries,
            _store: PyDict::new(py).into_any().unbind(),
            _path_index: PyDict::new(py).into_any().unbind(),
            _key_index: PyDict::new(py).into_any().unbind(),
            _lock: py.import("threading")?.getattr("Lock")?.call0()?.unbind(),
        })
    }

    /// A stable signature for a read range, independent of how the absent
    /// bounds were spelled.
    #[staticmethod]
    #[pyo3(signature = (*, start_line, end_line, offset, limit, encoding))]
    fn range_signature(
        start_line: Option<i64>,
        end_line: Option<i64>,
        offset: Option<i64>,
        limit: Option<i64>,
        encoding: &str,
    ) -> String {
        dedup::range_signature(start_line, end_line, offset, limit, encoding)
    }

    /// A stable hash over the content AND the size of the whole file.
    #[staticmethod]
    #[pyo3(signature = (content, *, total_bytes = None))]
    fn content_hash(content: &[u8], total_bytes: Option<i64>) -> String {
        dedup::content_hash(content, total_bytes)
    }

    /// The cache's path dimension for a tool that is not a workspace read.
    ///
    /// The arguments are written out with their keys sorted, so two calls that
    /// mean the same thing collide however they were spelled. They are written
    /// by the interpreter's own encoder — that encoder's output, including how
    /// it falls back on a value it cannot serialise, IS the definition of this
    /// key, and a second implementation of it would be a way for two processes
    /// to disagree rather than a translation.
    #[staticmethod]
    #[pyo3(signature = (tool_name, args))]
    fn tool_key(
        py: Python<'_>,
        tool_name: &str,
        args: Option<Bound<'_, PyAny>>,
    ) -> PyResult<String> {
        let json = py.import("json")?;
        let payload: Bound<'_, PyAny> = match &args {
            Some(value) if value.is_truthy()? => value.clone(),
            _ => PyDict::new(py).into_any(),
        };
        let kwargs = PyDict::new(py);
        kwargs.set_item("sort_keys", true)?;
        kwargs.set_item("ensure_ascii", false)?;
        // The builtin, not `object.__repr__`: a value that defines its own
        // repr must be written the way it says, or two spellings of the same
        // call would not collide.
        kwargs.set_item("default", py.import("builtins")?.getattr("repr")?)?;
        let canonical = match json.call_method("dumps", (payload,), Some(&kwargs)) {
            Ok(text) => text.extract::<String>()?,
            Err(_) => match &args {
                Some(value) => value.repr()?.extract()?,
                None => py.None().bind(py).repr()?.extract()?,
            },
        };
        Ok(dedup::tool_key(tool_name, &canonical))
    }

    /// The prior entry when its hash matches, and nothing otherwise.
    ///
    /// A non-`None` answer means "you have already read this" — the caller
    /// answers unchanged, with no content. There is no hash comparison after
    /// the lookup: the hash is part of the key, so anything found here was
    /// recorded under exactly this hash and the comparison could never fail.
    #[pyo3(signature = (
        *,
        session_id,
        agent_id,
        path,
        range_signature,
        content_hash,
        tenant_id = String::new(),
        workspace_id = String::new(),
        capability_fingerprint = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn check(
        &self,
        py: Python<'_>,
        session_id: &str,
        agent_id: &str,
        path: &str,
        range_signature: &str,
        content_hash: &str,
        tenant_id: String,
        workspace_id: String,
        capability_fingerprint: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if !dedup::cacheable(session_id, agent_id, path) {
            return Ok(py.None());
        }
        let key = build_cache_key_py(
            session_id,
            agent_id,
            path,
            range_signature,
            content_hash,
            tenant_id,
            workspace_id,
            capability_fingerprint,
        )?;
        let now = monotonic(py)?;
        self.acquire(py)?;
        let found = (|| -> PyResult<Py<PyAny>> {
            let entry = self._store.bind(py).call_method1("get", (key.as_str(),))?;
            if entry.is_none() {
                return Ok(py.None());
            }
            let recorded_at: f64 = entry.getattr("recorded_at")?.extract()?;
            if dedup::expired(now, recorded_at, self._ttl_seconds) {
                self.pop_locked(py, &key)?;
                return Ok(py.None());
            }
            Ok(entry.unbind())
        })();
        self.release(py);
        found
    }

    /// Record — or refresh — the latest hash for one read window.
    #[pyo3(signature = (
        *,
        session_id,
        agent_id,
        path,
        range_signature,
        content_hash,
        size_bytes,
        tenant_id = String::new(),
        workspace_id = String::new(),
        capability_fingerprint = None,
    ))]
    #[allow(clippy::too_many_arguments)]
    fn record(
        &self,
        py: Python<'_>,
        session_id: &str,
        agent_id: &str,
        path: &str,
        range_signature: &str,
        content_hash: &str,
        size_bytes: i64,
        tenant_id: String,
        workspace_id: String,
        capability_fingerprint: Option<Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        if !dedup::cacheable(session_id, agent_id, path) {
            return Ok(());
        }
        let key = build_cache_key_py(
            session_id,
            agent_id,
            path,
            range_signature,
            content_hash,
            tenant_id,
            workspace_id,
            capability_fingerprint,
        )?;
        let idx_key = PyTuple::new(py, [session_id, agent_id, path])?;
        let now = monotonic(py)?;
        self.acquire(py)?;
        let written = (|| -> PyResult<()> {
            let entry = Py::new(
                py,
                PyReadCacheEntry {
                    size_bytes,
                    recorded_at: now,
                },
            )?;
            let store = self._store.bind(py);
            store.set_item(key.as_str(), entry)?;
            let empty = PySet::empty(py)?;
            self._path_index
                .bind(py)
                .call_method1("setdefault", (&idx_key, empty))?
                .call_method1("add", (key.as_str(),))?;
            self._key_index.bind(py).set_item(key.as_str(), &idx_key)?;
            if store.len()? as i64 > self._max_entries {
                self.evict_oldest_locked(py)?;
            }
            Ok(())
        })();
        self.release(py);
        written
    }

    /// Clear every entry for a path after a write that may have changed it.
    ///
    /// The store key is a digest, so invalidation cannot re-derive every read
    /// window and hash that might be held for a path. The secondary index is
    /// what makes it possible: it names them, they are all dropped, and the
    /// index entry is pruned. This is the explicit half of edit detection — a
    /// write forces a fresh read of that path next time, whatever window or
    /// hash was cached.
    #[pyo3(signature = (*, session_id, agent_id, path))]
    fn invalidate_path(
        &self,
        py: Python<'_>,
        session_id: &str,
        agent_id: &str,
        path: &str,
    ) -> PyResult<()> {
        let idx_key = PyTuple::new(py, [session_id, agent_id, path])?;
        self.acquire(py)?;
        let dropped = (|| -> PyResult<()> {
            let held = self
                ._path_index
                .bind(py)
                .call_method1("get", (&idx_key, PyTuple::empty(py)))?;
            let keys: Vec<String> =
                PyList::new(py, held.try_iter()?.collect::<PyResult<Vec<_>>>()?)?.extract()?;
            for key in keys {
                self.pop_locked(py, &key)?;
            }
            Ok(())
        })();
        self.release(py);
        dropped
    }

    /// Remove one key from the store and both indexes; the caller holds the
    /// lock.
    ///
    /// The reverse index says which value-set holds the key, so exactly one is
    /// touched rather than all of them, and an index entry whose set has
    /// emptied is pruned — otherwise the secondary index would accumulate
    /// empty sets for the life of the process.
    #[pyo3(name = "_pop_unlocked")]
    fn pop_unlocked(&self, py: Python<'_>, key: &str) -> PyResult<()> {
        self.pop_locked(py, key)
    }

    /// Drop the oldest tenth of the entries; the caller holds the lock.
    ///
    /// A tenth at a time rather than one at a time, so the cost of eviction is
    /// amortised over the writes that follow it instead of being paid on every
    /// write once the cache is full.
    #[pyo3(name = "_evict_oldest_unlocked")]
    fn evict_oldest_unlocked(&self, py: Python<'_>) -> PyResult<()> {
        self.evict_oldest_locked(py)
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        self.acquire(py)?;
        let cleared = (|| -> PyResult<()> {
            self._store.bind(py).call_method0("clear")?;
            self._path_index.bind(py).call_method0("clear")?;
            self._key_index.bind(py).call_method0("clear")?;
            Ok(())
        })();
        self.release(py);
        cleared
    }

    fn size(&self, py: Python<'_>) -> PyResult<usize> {
        self.acquire(py)?;
        let count = self._store.bind(py).len();
        self.release(py);
        count
    }

    /// How many distinct `(session, agent, path)` entries the secondary index
    /// holds, so a caller can prove it stays bounded by the live store and
    /// never accumulates empty value-sets.
    fn path_index_size(&self, py: Python<'_>) -> PyResult<usize> {
        self.acquire(py)?;
        let count = self._path_index.bind(py).len();
        self.release(py);
        count
    }

    /// Both indexes and the store must agree, and no value-set may be empty.
    fn _assert_index_invariant(&self, py: Python<'_>) -> PyResult<()> {
        self.acquire(py)?;
        let checked = (|| -> PyResult<()> {
            let store_keys = PySet::empty(py)?;
            for key in self._store.bind(py).try_iter()? {
                store_keys.add(key?)?;
            }
            let forward = PySet::empty(py)?;
            for value in self
                ._path_index
                .bind(py)
                .call_method0("values")?
                .try_iter()?
            {
                let value = value?;
                if !value.is_truthy()? {
                    return Err(PyAssertionError::new_err(
                        "empty value-set leaked into _path_index",
                    ));
                }
                for key in value.try_iter()? {
                    forward.add(key?)?;
                }
            }
            if !forward.eq(&store_keys)? {
                return Err(PyAssertionError::new_err(
                    "forward _path_index out of sync with store",
                ));
            }
            let reverse = PySet::empty(py)?;
            for key in self._key_index.bind(py).try_iter()? {
                reverse.add(key?)?;
            }
            if !reverse.eq(&store_keys)? {
                return Err(PyAssertionError::new_err(
                    "reverse _key_index out of sync with store",
                ));
            }
            let items = self._key_index.bind(py).call_method0("items")?;
            for item in items.try_iter()? {
                let pair = item?;
                let key = pair.get_item(0)?;
                let idx_key = pair.get_item(1)?;
                let held = self
                    ._path_index
                    .bind(py)
                    .call_method1("get", (idx_key, PyFrozenSet::empty(py)?))?;
                if !held.contains(&key)? {
                    return Err(PyAssertionError::new_err(
                        "reverse _key_index points at a missing forward entry",
                    ));
                }
            }
            Ok(())
        })();
        self.release(py);
        checked
    }
}

pub fn register(parent: &Bound<'_, PyModule>) -> PyResult<()> {
    let m = register_submodule(
        parent,
        "read_dedup_cache",
        "protocore._native.runtime.read_dedup_cache",
    )?;
    m.add("_DEFAULT_TTL_SECONDS", DEFAULT_TTL_SECONDS)?;
    m.add("_DEFAULT_MAX_ENTRIES", DEFAULT_MAX_ENTRIES)?;
    m.add(
        "_NO_CAPABILITY",
        PyTuple::new(
            m.py(),
            [
                NO_CAPABILITY_SCOPE.into_pyobject(m.py())?.into_any(),
                PyFrozenSet::empty(m.py())?.into_any(),
            ],
        )?,
    )?;
    m.add_class::<PyReadCacheEntry>()?;
    m.add_class::<PyReadDedupCache>()?;
    m.add_function(wrap_pyfunction!(make_capability_fingerprint_py, &m)?)?;
    m.add_function(wrap_pyfunction!(make_dedup_key_py, &m)?)?;
    m.add_function(wrap_pyfunction!(build_cache_key_py, &m)?)?;
    Ok(())
}
