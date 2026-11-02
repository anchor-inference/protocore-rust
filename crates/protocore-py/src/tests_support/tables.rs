// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The tables an in-memory adapter keeps, as the containers a test reaches into.
//!
//! The reference states part of each adapter's surface as a plain dictionary or
//! list assigned in its constructor, and a test seeds one directly rather than
//! going through the adapter's own methods. Handing back a copy would let such
//! a test pass while changing nothing, so what is handed back is a view onto
//! the adapter's own state: a read answers what the adapter currently holds and
//! a write is what the adapter next answers with.

use pyo3::exceptions::{PyIndexError, PyKeyError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyModule};

/// Read the whole table, as pairs already rendered for a caller.
pub(crate) type Entries =
    Box<dyn Fn(Python<'_>) -> PyResult<Vec<(Py<PyAny>, Py<PyAny>)>> + Send + Sync>;
/// Write one entry, replacing whatever was at that key.
pub(crate) type Put =
    Box<dyn Fn(Python<'_>, &Bound<'_, PyAny>, &Bound<'_, PyAny>) -> PyResult<()> + Send + Sync>;
/// Remove one entry; reports whether there was one.
pub(crate) type Drop = Box<dyn Fn(Python<'_>, &Bound<'_, PyAny>) -> PyResult<bool> + Send + Sync>;
/// What a key with no entry reads as, for a table the reference defaults.
pub(crate) type Missing =
    Box<dyn Fn(Python<'_>, &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> + Send + Sync>;

/// One of an adapter's tables, as the mapping the reference keeps it in.
#[pyclass(
    frozen,
    name = "_AdapterTable",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct AdapterTable {
    label: String,
    entries: Entries,
    put: Put,
    remove: Drop,
    missing: Option<Missing>,
}

impl AdapterTable {
    pub(crate) fn new(
        py: Python<'_>,
        label: &str,
        entries: Entries,
        put: Put,
        remove: Drop,
        missing: Option<Missing>,
    ) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                label: label.to_string(),
                entries,
                put,
                remove,
                missing,
            },
        )
    }

    /// The value at a key, if the table holds one.
    ///
    /// The keys are compared the way a mapping compares them, so a caller may
    /// spell one however it likes as long as it reads as equal.
    fn lookup(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<Option<Py<PyAny>>> {
        for (held, value) in (self.entries)(py)? {
            if held.bind(py).eq(key)? {
                return Ok(Some(value));
            }
        }
        Ok(None)
    }

    /// The table as an ordinary dictionary, for a comparison or a listing.
    fn rendered<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for (key, value) in (self.entries)(py)? {
            out.set_item(key, value)?;
        }
        Ok(out)
    }

    fn absent(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyErr {
        let _ = py;
        PyKeyError::new_err(key.repr().map(|r| r.to_string()).unwrap_or_default())
    }
}

#[pymethods]
impl AdapterTable {
    fn __getitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        if let Some(value) = self.lookup(py, key)? {
            return Ok(value);
        }
        match self.missing.as_ref() {
            Some(missing) => missing(py, key),
            None => Err(self.absent(py, key)),
        }
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        (self.put)(py, key, value)
    }

    fn __delitem__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<()> {
        if (self.remove)(py, key)? {
            return Ok(());
        }
        Err(self.absent(py, key))
    }

    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        Ok((self.entries)(py)?.len())
    }

    fn __bool__(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(!(self.entries)(py)?.is_empty())
    }

    fn __contains__(&self, py: Python<'_>, key: &Bound<'_, PyAny>) -> PyResult<bool> {
        Ok(self.lookup(py, key)?.is_some())
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.rendered(py)?.call_method0("__iter__")?.unbind())
    }

    fn keys(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.rendered(py)?.call_method0("keys")?.unbind())
    }

    fn values(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.rendered(py)?.call_method0("values")?.unbind())
    }

    fn items(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.rendered(py)?.call_method0("items")?.unbind())
    }

    #[pyo3(signature = (key, default=None))]
    fn get(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        default: Option<Py<PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        match self.lookup(py, key)? {
            Some(value) => Ok(value),
            None => Ok(default.unwrap_or_else(|| py.None())),
        }
    }

    /// Remove a key and hand back what was there.
    ///
    /// A second argument stands in for a key that is not held; without one an
    /// absent key is an error, which is what a mapping does.
    #[pyo3(signature = (key, *default))]
    fn pop(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        default: &Bound<'_, pyo3::types::PyTuple>,
    ) -> PyResult<Py<PyAny>> {
        let held = self.lookup(py, key)?;
        if held.is_some() {
            (self.remove)(py, key)?;
        }
        match held {
            Some(value) => Ok(value),
            None => match default.get_item(0) {
                Ok(fallback) => Ok(fallback.unbind()),
                Err(_) => Err(self.absent(py, key)),
            },
        }
    }

    #[pyo3(signature = (key, default=None))]
    fn setdefault(
        &self,
        py: Python<'_>,
        key: &Bound<'_, PyAny>,
        default: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if let Some(value) = self.lookup(py, key)? {
            return Ok(value);
        }
        let default = match default {
            Some(value) => value,
            None => py.None().into_bound(py),
        };
        (self.put)(py, key, &default)?;
        self.lookup(py, key)?
            .map_or_else(|| Ok(default.unbind()), Ok)
    }

    fn update(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<()> {
        let items = if other.hasattr("items")? {
            other.call_method0("items")?
        } else {
            other.clone()
        };
        for pair in items.try_iter()? {
            let pair = pair?;
            (self.put)(py, &pair.get_item(0)?, &pair.get_item(1)?)?;
        }
        Ok(())
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        for (key, _) in (self.entries)(py)? {
            (self.remove)(py, key.bind(py))?;
        }
        Ok(())
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(mine) = other.cast::<Self>() {
            return self.rendered(py)?.eq(mine.get().rendered(py)?);
        }
        self.rendered(py)?.eq(other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!("{}({})", self.label, self.rendered(py)?.repr()?))
    }
}

/// Read the whole sequence, as entries already rendered for a caller.
pub(crate) type Read = Box<dyn Fn(Python<'_>) -> PyResult<Vec<Py<PyAny>>> + Send + Sync>;
/// Write the whole sequence back.
pub(crate) type Write = Box<dyn Fn(Python<'_>, &Bound<'_, PyList>) -> PyResult<()> + Send + Sync>;

/// One list an adapter holds inside a table, as the list the reference keeps.
///
/// Every change goes through the whole list, because the entry it belongs to
/// is written as a whole: appending to what a table handed back is therefore
/// seen by the adapter, which is the reason this exists rather than a copy.
#[pyclass(
    frozen,
    name = "_AdapterSequence",
    module = "protocore.tests_support.adapters"
)]
pub(crate) struct AdapterSequence {
    label: String,
    read: Read,
    write: Write,
}

impl AdapterSequence {
    pub(crate) fn new(py: Python<'_>, label: &str, read: Read, write: Write) -> PyResult<Py<Self>> {
        Py::new(
            py,
            Self {
                label: label.to_string(),
                read,
                write,
            },
        )
    }

    fn rendered<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyList>> {
        PyList::new(py, (self.read)(py)?)
    }

    fn store(&self, py: Python<'_>, held: &Bound<'_, PyList>) -> PyResult<()> {
        (self.write)(py, held)
    }
}

#[pymethods]
impl AdapterSequence {
    fn __len__(&self, py: Python<'_>) -> PyResult<usize> {
        Ok((self.read)(py)?.len())
    }

    fn __bool__(&self, py: Python<'_>) -> PyResult<bool> {
        Ok(!(self.read)(py)?.is_empty())
    }

    fn __iter__(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        Ok(self.rendered(py)?.call_method0("__iter__")?.unbind())
    }

    /// One entry, or the slice of them a caller asked for.
    fn __getitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
        Ok(self.rendered(py)?.as_any().get_item(index)?.unbind())
    }

    fn __setitem__(
        &self,
        py: Python<'_>,
        index: &Bound<'_, PyAny>,
        value: &Bound<'_, PyAny>,
    ) -> PyResult<()> {
        let held = self.rendered(py)?;
        held.as_any().set_item(index, value)?;
        self.store(py, &held)
    }

    fn __delitem__(&self, py: Python<'_>, index: &Bound<'_, PyAny>) -> PyResult<()> {
        let held = self.rendered(py)?;
        held.as_any().del_item(index)?;
        self.store(py, &held)
    }

    fn __contains__(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<bool> {
        self.rendered(py)?.contains(value)
    }

    fn append(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let held = self.rendered(py)?;
        held.append(value)?;
        self.store(py, &held)
    }

    fn extend(&self, py: Python<'_>, values: &Bound<'_, PyAny>) -> PyResult<()> {
        let held = self.rendered(py)?;
        for value in values.try_iter()? {
            held.append(value?)?;
        }
        self.store(py, &held)
    }

    fn insert(&self, py: Python<'_>, index: usize, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let held = self.rendered(py)?;
        held.insert(index, value)?;
        self.store(py, &held)
    }

    #[pyo3(signature = (index=-1))]
    fn pop(&self, py: Python<'_>, index: isize) -> PyResult<Py<PyAny>> {
        let held = self.rendered(py)?;
        let length = held.len() as isize;
        let at = if index < 0 { length + index } else { index };
        if at < 0 || at >= length {
            return Err(PyIndexError::new_err("pop index out of range"));
        }
        let taken = held.get_item(at as usize)?.unbind();
        held.del_item(at as usize)?;
        self.store(py, &held)?;
        Ok(taken)
    }

    fn remove(&self, py: Python<'_>, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let held = self.rendered(py)?;
        for (at, entry) in held.iter().enumerate() {
            if entry.eq(value)? {
                held.del_item(at)?;
                return self.store(py, &held);
            }
        }
        Err(PyValueError::new_err("list.remove(x): x not in list"))
    }

    fn clear(&self, py: Python<'_>) -> PyResult<()> {
        self.store(py, &PyList::empty(py))
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        if let Ok(mine) = other.cast::<Self>() {
            return self.rendered(py)?.eq(mine.get().rendered(py)?);
        }
        self.rendered(py)?.eq(other)
    }

    fn __repr__(&self, py: Python<'_>) -> PyResult<String> {
        Ok(format!("{}({})", self.label, self.rendered(py)?.repr()?))
    }
}

pub fn register(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_class::<AdapterTable>()?;
    m.add_class::<AdapterSequence>()?;
    Ok(())
}
