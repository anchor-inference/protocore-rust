// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The upcaster chain's view of a Python payload: the host's own objects,
//! read in place.
//!
//! A value the chain does not rebuild is handed on as the same object, as
//! the reference hands it on (`dict(snapshot)` and `{**x, ...}` are shallow);
//! the dicts and lists it does build are new, plain `dict`s and `list`s.
//! Kinds are the reference's `isinstance` tests (subclasses included), and
//! comparisons, truth and `str()` are Python's own. A `dict` subclass is read
//! through the `dict` C API (its overridden `get` or `items`, if any, is not
//! called).

use std::borrow::Cow;

use protocore::contracts::snapshot::{
    Payload, SchemaVersion, Shape, SnapshotSchemaError, UpcasterInputError, VersionNumber,
};
use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{PyBool, PyDict, PyInt, PyList, PyMapping, PyString};

use crate::bind::leaves::facade_attr;

use super::MODULE;

/// A failure of the chain on Python values.
pub(crate) enum ChainError {
    /// A Python exception, raised as it is.
    Py(PyErr),
    /// The reference's `SnapshotSchemaError`.
    Schema(SnapshotSchemaError),
    /// A built-in step handed a non-`dict`.
    Input(UpcasterInputError),
}

impl From<PyErr> for ChainError {
    fn from(error: PyErr) -> Self {
        Self::Py(error)
    }
}

impl From<SnapshotSchemaError> for ChainError {
    fn from(error: SnapshotSchemaError) -> Self {
        Self::Schema(error)
    }
}

impl From<UpcasterInputError> for ChainError {
    fn from(error: UpcasterInputError) -> Self {
        Self::Input(error)
    }
}

impl ChainError {
    /// The exception Python sees: the facade's `SnapshotSchemaError` for a
    /// refusal of the schema.
    pub(crate) fn into_py(self, py: Python<'_>) -> PyErr {
        match self {
            Self::Py(error) => error,
            Self::Schema(error) => {
                match facade_attr(py, MODULE, "SnapshotSchemaError")
                    .and_then(|class| class.call1((error.message(),)))
                {
                    Ok(instance) => PyErr::from_value(instance),
                    Err(error) => error,
                }
            }
            Self::Input(error) => PyTypeError::new_err(error.to_string()),
        }
    }
}

/// A value of a Python payload.
#[derive(Clone)]
pub(crate) struct PyPayload<'py>(pub(crate) Bound<'py, PyAny>);

impl<'py> PyPayload<'py> {
    fn key(&self, key: &str) -> Bound<'py, PyString> {
        PyString::intern(self.0.py(), key)
    }

    fn dict(&self) -> Result<&Bound<'py, PyDict>, ChainError> {
        Ok(self.0.cast::<PyDict>().map_err(PyErr::from)?)
    }

    fn new_dict(
        py: Python<'py>,
        entries: Vec<(&'static str, Self)>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let dict = PyDict::new(py);
        for (key, value) in entries {
            dict.set_item(PyString::intern(py, key), value.0)?;
        }
        Ok(dict)
    }
}

impl<'py> Payload for PyPayload<'py> {
    type Cx = Python<'py>;
    type Error = ChainError;

    fn cx(&self) -> Python<'py> {
        self.0.py()
    }

    fn none(py: Python<'py>) -> Self {
        Self(py.None().into_bound(py))
    }

    fn int(py: Python<'py>, value: i64) -> Self {
        Self(PyInt::new(py, value).into_any())
    }

    fn text(py: Python<'py>, value: &str) -> Self {
        Self(PyString::new(py, value).into_any())
    }

    fn list(py: Python<'py>, items: Vec<Self>) -> Result<Self, ChainError> {
        Ok(Self(
            PyList::new(py, items.into_iter().map(|item| item.0))?.into_any(),
        ))
    }

    fn map(py: Python<'py>, entries: Vec<(&'static str, Self)>) -> Result<Self, ChainError> {
        Ok(Self(Self::new_dict(py, entries)?.into_any()))
    }

    fn shape(&self) -> Shape {
        if self.0.is_instance_of::<PyDict>() {
            Shape::Map
        } else if self.0.is_instance_of::<PyList>() {
            Shape::List
        } else if self.0.is_instance_of::<PyString>() {
            Shape::Text
        } else {
            Shape::Other
        }
    }

    fn type_name(&self) -> Result<String, ChainError> {
        Ok(self.0.get_type().name()?.to_string())
    }

    fn display(&self) -> Result<String, ChainError> {
        let py = self.0.py();
        let text = py
            .import("builtins")?
            .getattr("format")?
            .call1((&self.0,))?;
        Ok(text.extract::<String>()?)
    }

    fn schema_version(&self) -> Result<SchemaVersion, ChainError> {
        if self.0.is_instance_of::<PyBool>() || !self.0.is_instance_of::<PyInt>() {
            return Ok(SchemaVersion::NotInt);
        }
        Ok(SchemaVersion::Int(match self.0.extract::<i64>() {
            Ok(value) => VersionNumber::Small(value),
            Err(_) => VersionNumber::Big {
                negative: self.0.lt(0)?,
            },
        }))
    }

    fn eq_text(&self, text: &str) -> Result<bool, ChainError> {
        if let Ok(value) = self.0.cast_exact::<PyString>()
            && let Ok(value) = value.to_str()
        {
            return Ok(value == text);
        }
        Ok(self.0.eq(text)?)
    }

    fn ne_text(&self, text: &str) -> Result<bool, ChainError> {
        if let Ok(value) = self.0.cast_exact::<PyString>()
            && let Ok(value) = value.to_str()
        {
            return Ok(value != text);
        }
        Ok(self.0.ne(text)?)
    }

    fn eq_value(&self, other: &Self) -> Result<bool, ChainError> {
        Ok(self.0.eq(&other.0)?)
    }

    fn truthy(&self) -> Result<bool, ChainError> {
        Ok(self.0.is_truthy()?)
    }

    fn to_text(&self) -> Result<Self, ChainError> {
        Ok(Self(self.0.str()?.into_any()))
    }

    fn utf8(&self) -> Result<Option<Cow<'_, str>>, ChainError> {
        match self.0.cast::<PyString>() {
            Ok(text) => Ok(Some(Cow::Owned(text.to_str()?.to_owned()))),
            Err(_) => Ok(None),
        }
    }

    fn items(&self) -> Result<Option<Vec<Self>>, ChainError> {
        match self.0.cast::<PyList>() {
            Ok(list) => Ok(Some(list.iter().map(Self).collect())),
            Err(_) => Ok(None),
        }
    }

    fn get(&self, key: &str) -> Result<Self, ChainError> {
        let py = self.0.py();
        Ok(Self(
            self.dict()?
                .get_item(self.key(key))?
                .unwrap_or_else(|| py.None().into_bound(py)),
        ))
    }

    fn contains(&self, key: &str) -> Result<bool, ChainError> {
        Ok(self.dict()?.contains(self.key(key))?)
    }

    fn copy_map(self) -> Result<Self, ChainError> {
        Ok(Self(self.dict()?.copy()?.into_any()))
    }

    fn without(self, keys: &[&str]) -> Result<Self, ChainError> {
        let py = self.0.py();
        let out = PyDict::new(py);
        for (key, value) in self.dict()?.iter() {
            let mut dropped = false;
            for name in keys {
                if key.eq(PyString::intern(py, name))? {
                    dropped = true;
                    break;
                }
            }
            if !dropped {
                out.set_item(key, value)?;
            }
        }
        Ok(Self(out.into_any()))
    }

    fn with_defaults(self, defaults: Vec<(&'static str, Self)>) -> Result<Self, ChainError> {
        let out = Self::new_dict(self.0.py(), defaults)?;
        out.update(self.dict()?.cast::<PyMapping>().map_err(PyErr::from)?)?;
        Ok(Self(out.into_any()))
    }

    fn set(&mut self, key: &str, value: Self) -> Result<(), ChainError> {
        Ok(self.0.set_item(self.key(key), value.0)?)
    }

    fn set_default(&mut self, key: &str, value: Self) -> Result<(), ChainError> {
        let key = self.key(key);
        let dict = self.dict()?;
        if !dict.contains(&key)? {
            dict.set_item(key, value.0)?;
        }
        Ok(())
    }

    fn map_list_field(
        self,
        key: &str,
        copy_otherwise: bool,
        f: &mut dyn FnMut(Self) -> Result<Self, ChainError>,
    ) -> Result<Self, ChainError> {
        let py = self.0.py();
        let key = self.key(key);
        let dict = self.dict()?;
        let field = dict.get_item(&key)?;
        if let Some(list) = field.as_ref().and_then(|value| value.cast::<PyList>().ok()) {
            let lifted = PyList::empty(py);
            for item in list.iter() {
                lifted.append(f(Self(item))?.0)?;
            }
            let out = dict.copy()?;
            out.set_item(key, lifted)?;
            return Ok(Self(out.into_any()));
        }
        if copy_otherwise {
            return self.copy_map();
        }
        Ok(self)
    }

    fn update_map_field(
        &mut self,
        key: &str,
        f: &mut dyn FnMut(&mut Self) -> Result<(), ChainError>,
    ) -> Result<(), ChainError> {
        let key = self.key(key);
        let dict = self.dict()?;
        let Some(field) = dict.get_item(&key)? else {
            return Ok(());
        };
        let Ok(inner) = field.cast::<PyDict>() else {
            return Ok(());
        };
        let mut copy = Self(inner.copy()?.into_any());
        f(&mut copy)?;
        dict.set_item(key, copy.0)?;
        Ok(())
    }
}
