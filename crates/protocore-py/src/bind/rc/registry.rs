// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ConstantGroup` and `ConstantsRegistry` of `protocore.contracts.config`.
//!
//! A group holds descriptor and relationship objects as the host built them
//! (a live annotation, a default of any type, a predicate), so it keeps the
//! objects rather than their documents: `group.specs[0].annotation` is the
//! annotation that was declared. It answers as the reference's frozen model
//! does (construction and validation from keywords, a mapping or JSON, dumps,
//! equality, hashing). The registry keeps its state where the reference
//! does, in `_owning`, `_provisional` and `_cross_group`, and reaches every
//! group, descriptor and relationship through their methods, so a host's
//! subclass of any of them is honoured.

use pyo3::exceptions::PyTypeError;
use pyo3::prelude::*;
use pyo3::types::{
    PyBool, PyDict, PyFrozenSet, PyInt, PyList, PyModule, PyString, PyTuple, PyType,
};
use serde_json::Value;

use protocore::contracts::config::{python_str_repr, validate_group};

use super::config::{
    MODULE, contract_error, group_invariant_class, invariant_shape, logger, spec_class, spec_data,
};
use crate::types::model::ModelInput;
use crate::types::pydantic::{
    is_depth_refusal, json_from_py, json_to_py, pydantic_validation_error, refuse_deep_text,
};

const TITLE: &str = "ConstantGroup";
const FIELDS: [&str; 6] = [
    "key",
    "owner",
    "description",
    "specs",
    "invariants",
    "provisional",
];

fn invalid(py: Python<'_>, message: String) -> PyErr {
    pydantic_validation_error(py, TITLE, &message)
}

/// Whether `text` is JSON the reference's reader reads: serde reads it, or it
/// is nested past what serde reads and the reference's reader takes it.
fn reads_as_json(py: Python<'_>, text: &str) -> bool {
    match serde_json::from_str::<Value>(text) {
        Ok(_) => true,
        Err(error) => is_depth_refusal(&error) && refuse_deep_text(py, TITLE, text).is_ok(),
    }
}

/// A refusal of the group's own reading, worded as the pin words it (one
/// line per field, see `types::model::reworded_refusal`).
fn reworded(
    py: Python<'_>,
    called: &Bound<'_, PyType>,
    input: ModelInput<'_, '_>,
    err: PyErr,
) -> PyErr {
    let native = py.get_type::<PyConstantGroup>();
    crate::types::model::reworded_refusal(py, &native, called, input, err)
}

#[pyclass(
    frozen,
    subclass,
    name = "ConstantGroup",
    module = "protocore.contracts.config"
)]
pub(crate) struct PyConstantGroup {
    key: String,
    owner: String,
    description: String,
    specs: Py<PyTuple>,
    invariants: Py<PyTuple>,
    provisional: bool,
    /// The fields the caller supplied (`model_fields_set`), in declaration
    /// order.
    fields_set: Vec<&'static str>,
}

/// The names of `FIELDS` that `mapping` holds.
fn supplied(mapping: &Bound<'_, PyDict>) -> PyResult<Vec<&'static str>> {
    let mut out = Vec::new();
    for name in FIELDS {
        if mapping.contains(name)? {
            out.push(name);
        }
    }
    Ok(out)
}

crate::gc::gc_class!(PyConstantGroup {
    traverse: [specs, invariants]
});

fn text_field(py: Python<'_>, name: &str, value: &Bound<'_, PyAny>) -> PyResult<String> {
    if !value.is_instance_of::<PyString>() {
        return Err(invalid(
            py,
            format!("{name}: Input should be a valid string"),
        ));
    }
    value.extract()
}

fn bool_field(py: Python<'_>, name: &str, value: &Bound<'_, PyAny>) -> PyResult<bool> {
    if value.is_instance_of::<PyBool>() {
        return value.extract();
    }
    if value.is_instance_of::<PyInt>() {
        match value.extract::<i64>() {
            Ok(0) => return Ok(false),
            Ok(1) => return Ok(true),
            _ => {}
        }
    }
    if let Ok(text) = value.extract::<String>() {
        match text.trim().to_ascii_lowercase().as_str() {
            "0" | "off" | "f" | "false" | "n" | "no" => return Ok(false),
            "1" | "on" | "t" | "true" | "y" | "yes" => return Ok(true),
            _ => {}
        }
    }
    Err(invalid(
        py,
        format!("{name}: Input should be a valid boolean, unable to interpret input"),
    ))
}

/// The items of a tuple field: each one `class` already, or a mapping read
/// as one.
fn items_of<'py>(
    py: Python<'py>,
    name: &str,
    value: &Bound<'py, PyAny>,
    class: &Bound<'py, PyType>,
) -> PyResult<Bound<'py, PyTuple>> {
    if value.is_instance_of::<PyString>()
        || value.is_instance_of::<PyDict>()
        || value.try_iter().is_err()
    {
        return Err(invalid(
            py,
            format!("{name}: Input should be a valid tuple"),
        ));
    }
    let mut items = Vec::new();
    for (index, item) in value.try_iter()?.enumerate() {
        let item = item?;
        if item.is_instance(class)? {
            items.push(item);
        } else if item.is_instance_of::<PyDict>() {
            items.push(class.call_method1("model_validate", (item,))?);
        } else {
            let expected = class.name()?;
            return Err(invalid(
                py,
                format!(
                    "{name}.{index}: Input should be a valid dictionary or instance of {expected}"
                ),
            ));
        }
    }
    PyTuple::new(py, items)
}

impl PyConstantGroup {
    /// A group read from a mapping of its fields, validated.
    fn read(py: Python<'_>, input: &Bound<'_, PyAny>) -> PyResult<Self> {
        let Ok(mapping) = input.cast::<PyDict>() else {
            return Err(invalid(
                py,
                format!("Input should be a valid dictionary or instance of {TITLE}"),
            ));
        };
        for key in mapping.keys() {
            let name: String = key.extract()?;
            if !FIELDS.contains(&name.as_str()) {
                return Err(invalid(
                    py,
                    format!("{name}: Extra inputs are not permitted"),
                ));
            }
        }
        let required = |name: &str| -> PyResult<Bound<'_, PyAny>> {
            mapping
                .get_item(name)?
                .ok_or_else(|| invalid(py, format!("{name}: Field required")))
        };
        let key = text_field(py, "key", &required("key")?)?;
        let owner = text_field(py, "owner", &required("owner")?)?;
        let description = match mapping.get_item("description")? {
            Some(value) => text_field(py, "description", &value)?,
            None => String::new(),
        };
        let provisional = match mapping.get_item("provisional")? {
            Some(value) => bool_field(py, "provisional", &value)?,
            None => false,
        };
        let specs = match mapping.get_item("specs")? {
            Some(value) => items_of(py, "specs", &value, &spec_class(py))?,
            None => PyTuple::empty(py),
        };
        let invariants = match mapping.get_item("invariants")? {
            Some(value) => items_of(py, "invariants", &value, &group_invariant_class(py))?,
            None => PyTuple::empty(py),
        };
        let mut spec_shapes = Vec::with_capacity(specs.len());
        for spec in specs.iter() {
            let data = spec_data(&spec)?;
            spec_shapes.push((data.name, data.group));
        }
        let mut invariant_shapes = Vec::with_capacity(invariants.len());
        for invariant in invariants.iter() {
            invariant_shapes.push(invariant_shape(&invariant)?);
        }
        validate_group(&key, &owner, &spec_shapes, &invariant_shapes)
            .map_err(|message| invalid(py, message))?;
        Ok(Self {
            key,
            owner,
            description,
            specs: specs.unbind(),
            invariants: invariants.unbind(),
            provisional,
            fields_set: supplied(mapping)?,
        })
    }

    fn values<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyTuple>> {
        PyTuple::new(
            py,
            [
                PyString::new(py, &self.key).into_any(),
                PyString::new(py, &self.owner).into_any(),
                PyString::new(py, &self.description).into_any(),
                self.specs.bind(py).clone().into_any(),
                self.invariants.bind(py).clone().into_any(),
                PyBool::new(py, self.provisional).to_owned().into_any(),
            ],
        )
    }

    fn copy(&self, py: Python<'_>) -> Self {
        Self {
            key: self.key.clone(),
            owner: self.owner.clone(),
            description: self.description.clone(),
            specs: self.specs.clone_ref(py),
            invariants: self.invariants.clone_ref(py),
            provisional: self.provisional,
            fields_set: self.fields_set.clone(),
        }
    }
}

/// Whether a dump's `include`/`exclude` keeps `name` at the top level.
fn kept(
    name: &str,
    include: Option<&Bound<'_, PyAny>>,
    exclude: Option<&Bound<'_, PyAny>>,
) -> PyResult<bool> {
    if let Some(include) = include
        && !include.contains(name)?
    {
        return Ok(false);
    }
    if let Some(exclude) = exclude
        && exclude.contains(name)?
    {
        if let Ok(mapping) = exclude.cast::<PyDict>()
            && let Some(entry) = mapping.get_item(name)?
        {
            return Ok(!(entry.is(exclude.py().Ellipsis())
                || entry.is_truthy()? && entry.is_instance_of::<PyBool>()));
        }
        return Ok(false);
    }
    Ok(true)
}

thread_local! {
    /// The group the next `ConstantGroup.__new__` on this thread hands out:
    /// `of_class` sets it to make an instance of a Python subclass out of a
    /// value already read.
    static PREPARED: std::cell::RefCell<Option<PyConstantGroup>> =
        const { std::cell::RefCell::new(None) };
}

/// `value` as an object of `cls`, the class a classmethod was called on (or
/// the class of the instance copied): a Python subclass's, as Pydantic's
/// constructors make one.
fn of_class(cls: &Bound<'_, PyType>, value: PyConstantGroup) -> PyResult<Py<PyAny>> {
    let py = cls.py();
    let native = py.get_type::<PyConstantGroup>();
    if cls.is(&native) {
        return Ok(Py::new(py, value)?.into_any());
    }
    PREPARED.with(|slot| *slot.borrow_mut() = Some(value));
    let made = native.getattr(pyo3::intern!(py, "__new__"))?.call1((cls,));
    PREPARED.with(|slot| slot.borrow_mut().take());
    Ok(made?.unbind())
}

#[pymethods]
impl PyConstantGroup {
    #[new]
    #[pyo3(signature = (**kwargs))]
    fn new(py: Python<'_>, kwargs: Option<&Bound<'_, PyDict>>) -> PyResult<Self> {
        if let Some(prepared) = PREPARED.with(|slot| slot.borrow_mut().take()) {
            return Ok(prepared);
        }
        let empty = PyDict::new(py);
        let given = kwargs.unwrap_or(&empty).as_any();
        crate::types::model_input::check_nested(
            py,
            crate::types::model_input::Title::Name(TITLE),
            TITLE,
            given,
            false,
        )
        .and_then(|()| Self::read(py, given))
        .map_err(|err| {
            reworded(
                py,
                &py.get_type::<Self>(),
                ModelInput::Python(Some(given)),
                err,
            )
        })
    }

    /// A Python subclass of the group: its `model_post_init`, when it
    /// defines one, is called after every constructor.
    #[classmethod]
    #[pyo3(signature = (**kwargs))]
    fn __init_subclass__(
        cls: &Bound<'_, PyType>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<()> {
        if kwargs.is_some_and(|k| !k.is_empty()) {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "{}.__init_subclass__() takes no keyword arguments",
                cls.qualname()?
            )));
        }
        let py = cls.py();
        crate::types::model::install_group_subclass(cls, &py.get_type::<PyConstantGroup>())
    }

    #[getter]
    fn key(&self) -> &str {
        &self.key
    }
    #[getter]
    fn owner(&self) -> &str {
        &self.owner
    }
    #[getter]
    fn description(&self) -> &str {
        &self.description
    }
    #[getter]
    fn specs(&self, py: Python<'_>) -> Py<PyTuple> {
        self.specs.clone_ref(py)
    }
    #[getter]
    fn invariants(&self, py: Python<'_>) -> Py<PyTuple> {
        self.invariants.clone_ref(py)
    }
    #[getter]
    fn provisional(&self) -> bool {
        self.provisional
    }

    /// Every constant name this group carries.
    #[getter]
    fn names<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyFrozenSet>> {
        let mut names = Vec::new();
        for spec in self.specs.bind(py).iter() {
            names.push(spec.getattr("name")?);
        }
        PyFrozenSet::new(py, names)
    }

    /// Return the spec for `name`, or raise `UnknownConstantError`.
    fn spec<'py>(&self, py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
        for spec in self.specs.bind(py).iter() {
            if spec.getattr("name")?.extract::<String>()? == name {
                return Ok(spec);
            }
        }
        Err(contract_error(
            py,
            "UnknownConstantError",
            format!(
                "{name} is not declared by group {}",
                python_str_repr(&self.key)
            ),
        ))
    }

    /// Every constant's default, as a plain mapping.
    fn defaults<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, PyDict>> {
        let out = PyDict::new(py);
        for spec in self.specs.bind(py).iter() {
            out.set_item(spec.getattr("name")?, spec.getattr("default")?)?;
        }
        Ok(out)
    }

    /// Return every relationship of this group that `values` break.
    fn check<'py>(
        &self,
        py: Python<'py>,
        values: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let mut found = Vec::new();
        for invariant in self.invariants.bind(py).iter() {
            let violation = invariant.call_method1("check", (values,))?;
            if !violation.is_none() {
                found.push(violation);
            }
        }
        PyTuple::new(py, found)
    }

    #[pyo3(signature = (**kwargs))]
    fn model_dump<'py>(
        &self,
        py: Python<'py>,
        kwargs: Option<&Bound<'py, PyDict>>,
    ) -> PyResult<Bound<'py, PyDict>> {
        let nested = PyDict::new(py);
        let (mut include, mut exclude) = (None, None);
        let mut json = false;
        if let Some(kwargs) = kwargs {
            for (key, value) in kwargs.iter() {
                match key.extract::<String>()?.as_str() {
                    "include" => include = Some(value).filter(|v| !v.is_none()),
                    "exclude" => exclude = Some(value).filter(|v| !v.is_none()),
                    "mode" => {
                        json = value.extract::<String>().is_ok_and(|mode| mode == "json");
                        nested.set_item(key, value)?;
                    }
                    _ => nested.set_item(key, value)?,
                }
            }
        }
        let out = PyDict::new(py);
        let values = self.values(py)?;
        for (name, value) in FIELDS.iter().zip(values.iter()) {
            if !kept(name, include.as_ref(), exclude.as_ref())? {
                continue;
            }
            if *name == "specs" || *name == "invariants" {
                let mut dumped = Vec::new();
                for item in value.try_iter()? {
                    dumped.push(item?.call_method("model_dump", (), Some(&nested))?);
                }
                if json {
                    out.set_item(*name, PyList::new(py, dumped)?)?;
                } else {
                    out.set_item(*name, PyTuple::new(py, dumped)?)?;
                }
            } else {
                out.set_item(*name, value)?;
            }
        }
        Ok(out)
    }

    #[pyo3(signature = (**kwargs))]
    fn model_dump_json(
        slf: &Bound<'_, Self>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<String> {
        let py = slf.py();
        let options = PyDict::new(py);
        let mut indent: Option<usize> = None;
        if let Some(kwargs) = kwargs {
            for (key, value) in kwargs.iter() {
                if key.extract::<String>()? == "indent" {
                    indent = value.extract::<Option<usize>>()?;
                } else {
                    options.set_item(key, value)?;
                }
            }
        }
        options.set_item("mode", "json")?;
        let dumped = slf.call_method("model_dump", (), Some(&options))?;
        let document = json_from_py(&dumped)?;
        // An integer past 64 bits stands in the document as an object
        // (`protocore::json_utils::marker`): the text carries the number.
        let text = match indent {
            None => protocore::json_utils::marker::document_to_string(&document),
            Some(width) => {
                let pad = " ".repeat(width);
                let formatter = serde_json::ser::PrettyFormatter::with_indent(pad.as_bytes());
                protocore::json_utils::marker::document_to_vec_with(&document, formatter)
                    .map(|buffer| String::from_utf8(buffer).unwrap_or_default())
            }
        };
        text.map_err(|error| pyo3::exceptions::PyValueError::new_err(error.to_string()))
    }

    #[classmethod]
    #[pyo3(signature = (obj, **kwargs))]
    fn model_validate(
        cls: &Bound<'_, PyType>,
        obj: &Bound<'_, PyAny>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = kwargs;
        let py = cls.py();
        if obj.is_instance(cls)? {
            return Ok(obj.clone().unbind());
        }
        let read = crate::types::model_input::require_mapping(
            py,
            crate::types::model_input::Title::Class(cls),
            obj,
            false,
        )
        .and_then(|()| {
            crate::types::model_input::check_nested(
                py,
                crate::types::model_input::Title::Class(cls),
                TITLE,
                obj,
                false,
            )
        })
        .and_then(|()| Self::read(py, obj))
        .map_err(|err| reworded(py, cls, ModelInput::Python(Some(obj)), err))?;
        of_class(cls, read)
    }

    #[classmethod]
    #[pyo3(signature = (json_data, **kwargs))]
    fn model_validate_json(
        cls: &Bound<'_, PyType>,
        json_data: &Bound<'_, PyAny>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let _ = kwargs;
        let py = cls.py();
        // A str, bytes or bytearray is read; the text of bytes is UTF-8 without a byte order mark,
        // and bytes that are not JSON are refused with the bytes as the input, as the reference does.
        // A str that is not UTF-8 (a lone surrogate) is refused as the reference does too.
        let text: String = if let Ok(text) = json_data.cast::<PyString>()
            && let Ok(text) = text.to_str()
        {
            text.to_owned()
        } else if json_data.is_instance_of::<PyString>() {
            let found = crate::types::model::refusal_module(py)?
                .call_method1("refuse_json_input", (cls, json_data))?;
            return Err(if found.is_none() {
                pyo3::exceptions::PyTypeError::new_err("the JSON to read is a str of UTF-8")
            } else {
                PyErr::from_value(found)
            });
        } else {
            let bytes = if let Ok(bytes) = json_data.cast::<pyo3::types::PyBytes>() {
                Some(bytes.as_bytes().to_vec())
            } else if let Ok(bytes) = json_data.cast::<pyo3::types::PyByteArray>() {
                Some(bytes.to_vec())
            } else {
                None
            };
            let read = bytes
                .and_then(|bytes| String::from_utf8(bytes).ok())
                .filter(|text| !text.starts_with('\u{feff}') && reads_as_json(py, text));
            match read {
                Some(text) => text,
                None => {
                    let found = crate::types::model::refusal_module(py)?
                        .call_method1("refuse_json_input", (cls, json_data))?;
                    return Err(if found.is_none() {
                        pyo3::exceptions::PyTypeError::new_err(
                            "the JSON to read is a str, bytes or bytearray",
                        )
                    } else {
                        PyErr::from_value(found)
                    });
                }
            }
        };
        let read = (|| -> PyResult<Self> {
            let mapping = match serde_json::from_str::<Value>(&text) {
                Ok(document) => json_to_py(py, &document)?,
                // Nested past what serde reads: the reference's reader says
                // whether it is a document (it stops at 200 levels), and
                // Python's reads it.
                Err(error) if is_depth_refusal(&error) => {
                    refuse_deep_text(py, TITLE, &text)?;
                    py.import("json")?.call_method1("loads", (&text,))?.unbind()
                }
                Err(error) => return Err(invalid(py, format!("Invalid JSON: {error}"))),
            };
            crate::types::model_input::require_mapping(
                py,
                crate::types::model_input::Title::Class(cls),
                mapping.bind(py),
                true,
            )?;
            crate::types::model_input::check_nested(
                py,
                crate::types::model_input::Title::Class(cls),
                TITLE,
                mapping.bind(py),
                true,
            )?;
            Self::read(py, mapping.bind(py))
        })()
        .map_err(|err| reworded(py, cls, ModelInput::Json(&text), err))?;
        of_class(cls, read)
    }

    /// A copy with named fields replaced, without validation.
    #[pyo3(signature = (*, update=None, deep=false))]
    fn model_copy(
        slf: &Bound<'_, Self>,
        update: Option<&Bound<'_, PyDict>>,
        deep: bool,
    ) -> PyResult<Py<PyAny>> {
        let _ = deep;
        let py = slf.py();
        let mut copy = slf.get().copy(py);
        if let Some(update) = update {
            for (key, value) in update.iter() {
                if let Some(name) = FIELDS.iter().find(|name| key.eq(**name).unwrap_or(false))
                    && !copy.fields_set.contains(name)
                {
                    copy.fields_set.push(name);
                }
                match key.extract::<String>()?.as_str() {
                    "key" => copy.key = value.extract()?,
                    "owner" => copy.owner = value.extract()?,
                    "description" => copy.description = value.extract()?,
                    "provisional" => copy.provisional = value.is_truthy()?,
                    "specs" => {
                        copy.specs =
                            PyTuple::new(py, value.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
                                .unbind()
                    }
                    "invariants" => {
                        copy.invariants =
                            PyTuple::new(py, value.try_iter()?.collect::<PyResult<Vec<_>>>()?)?
                                .unbind();
                    }
                    other => {
                        return Err(PyTypeError::new_err(format!(
                            "{TITLE} has no field {other}"
                        )));
                    }
                }
            }
        }
        of_class(&slf.get_type(), copy)
    }

    fn __setattr__(&self, py: Python<'_>, name: &str, value: Bound<'_, PyAny>) -> PyResult<()> {
        Err(crate::types::pydantic::frozen_error(
            py, TITLE, name, &value,
        ))
    }

    /// The fields the caller supplied, as Pydantic records them.
    #[getter]
    fn model_fields_set<'py>(&self, py: Python<'py>) -> PyResult<Bound<'py, pyo3::types::PySet>> {
        pyo3::types::PySet::new(py, &self.fields_set)
    }

    /// The extra fields: none, as the class forbids them.
    #[getter]
    fn model_extra(&self, py: Python<'_>) -> Py<PyAny> {
        py.None()
    }

    /// A group of `values` without validation, as Pydantic's
    /// `model_construct` makes one: the defaults put in for what is left
    /// out, a name that is no field dropped, and `_fields_set` (or the
    /// names given) recorded as supplied. A value the group cannot hold
    /// (a required field left out, a value of another type) is refused
    /// with `UnbuiltError`, as the native group holds typed fields.
    #[classmethod]
    #[pyo3(signature = (_fields_set=None, **values))]
    fn model_construct(
        cls: &Bound<'_, PyType>,
        _fields_set: Option<Bound<'_, PyAny>>,
        values: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<Py<PyAny>> {
        let py = cls.py();
        let empty = PyDict::new(py);
        let values = values.unwrap_or(&empty);
        let unbuilt = |what: String| {
            crate::surface::unbuilt::note_unbuilt_hit();
            crate::surface::unbuilt::UnbuiltError::new_err(format!(
                "ConstantGroup.model_construct with {what} is not built: the native group holds \
                 typed fields (area rc)"
            ))
        };
        let text = |name: &str| -> PyResult<Option<String>> {
            match values.get_item(name)? {
                Some(value) => value
                    .extract::<String>()
                    .map(Some)
                    .map_err(|_| unbuilt(format!("{name} that is not text"))),
                None => Ok(None),
            }
        };
        let key = text("key")?.ok_or_else(|| unbuilt("key left out".into()))?;
        let owner = text("owner")?.ok_or_else(|| unbuilt("owner left out".into()))?;
        let description = text("description")?.unwrap_or_default();
        let provisional = match values.get_item("provisional")? {
            Some(value) => value
                .extract::<bool>()
                .map_err(|_| unbuilt("provisional that is not a bool".into()))?,
            None => false,
        };
        let tuple = |name: &str| -> PyResult<Py<PyTuple>> {
            match values.get_item(name)? {
                Some(value) => match value.cast_into::<PyTuple>() {
                    Ok(items) => Ok(items.unbind()),
                    Err(_) => Err(unbuilt(format!("{name} that is not a tuple"))),
                },
                None => Ok(PyTuple::empty(py).unbind()),
            }
        };
        let specs = tuple("specs")?;
        let invariants = tuple("invariants")?;
        let fields_set = match &_fields_set {
            Some(names) => {
                let mut out = Vec::new();
                for name in FIELDS {
                    if names.contains(name)? {
                        out.push(name);
                    }
                }
                out
            }
            None => supplied(values)?,
        };
        let made = Self {
            key,
            owner,
            description,
            specs,
            invariants,
            provisional,
            fields_set,
        };
        // Made as `model_validate` makes one: an object of the class called.
        of_class(cls, made)
    }

    fn __eq__(&self, py: Python<'_>, other: &Bound<'_, PyAny>) -> PyResult<bool> {
        let Ok(other) = other.cast::<Self>() else {
            return Ok(false);
        };
        self.values(py)?.eq(other.get().values(py)?)
    }

    fn __hash__(&self, py: Python<'_>) -> PyResult<isize> {
        self.values(py)?.hash()
    }

    fn __copy__(slf: &Bound<'_, Self>) -> PyResult<Py<PyAny>> {
        of_class(&slf.get_type(), slf.get().copy(slf.py()))
    }

    #[pyo3(signature = (memo=None))]
    fn __deepcopy__(slf: &Bound<'_, Self>, memo: Option<Bound<'_, PyAny>>) -> PyResult<Py<PyAny>> {
        let _ = memo;
        of_class(&slf.get_type(), slf.get().copy(slf.py()))
    }
}

crate::model_class_meta!(PyConstantGroup, "ConstantGroup");
crate::model_pydantic_schema!(PyConstantGroup);

/// The class `ConstantGroup`.
pub(super) fn group_class(py: Python<'_>) -> Bound<'_, PyType> {
    py.get_type::<PyConstantGroup>()
}

// ---- ConstantsRegistry ----------------------------------------------------

/// The declaration half of a registry: who owns what, and what is legal.
#[pyclass(
    subclass,
    dict,
    name = "ConstantsRegistry",
    module = "protocore.contracts.config"
)]
struct PyConstantsRegistry;

fn names_of(group: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let mut names: Vec<String> = Vec::new();
    for name in group.getattr("names")?.try_iter()? {
        names.push(name?.extract()?);
    }
    Ok(names)
}

fn clash(a: &Bound<'_, PyAny>, b: &Bound<'_, PyAny>) -> PyResult<Vec<String>> {
    let theirs = names_of(b)?;
    let mut shared: Vec<String> = names_of(a)?
        .into_iter()
        .filter(|name| theirs.contains(name))
        .collect();
    shared.sort();
    Ok(shared)
}

fn repr_of(value: &Bound<'_, PyAny>) -> PyResult<String> {
    Ok(value.repr()?.to_string())
}

fn is_error(py: Python<'_>, error: &PyErr, class: &str) -> PyResult<bool> {
    let kind = py.import(MODULE)?.getattr(class)?;
    Ok(error.is_instance(py, &kind))
}

#[pymethods]
impl PyConstantsRegistry {
    #[new]
    #[pyo3(signature = (*args, **kwargs))]
    fn new(args: &Bound<'_, PyTuple>, kwargs: Option<&Bound<'_, PyDict>>) -> Self {
        let _ = (args, kwargs);
        Self
    }

    #[pyo3(signature = (cross_group_invariants=None))]
    fn __init__(
        slf: &Bound<'_, Self>,
        cross_group_invariants: Option<Bound<'_, PyAny>>,
    ) -> PyResult<()> {
        let py = slf.py();
        let cross = match cross_group_invariants {
            Some(given) => given,
            None => py
                .import("protocore._rs.contracts.config")?
                .getattr("CROSS_GROUP_INVARIANTS")?,
        };
        slf.setattr("_owning", PyList::empty(py))?;
        slf.setattr("_provisional", PyList::empty(py))?;
        slf.setattr("_cross_group", cross)?;
        Ok(())
    }

    /// Every declared group, owning groups first.
    #[getter]
    fn groups<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let mut all: Vec<Bound<'py, PyAny>> = Vec::new();
        for list in ["_owning", "_provisional"] {
            for group in slf.getattr(list)?.try_iter()? {
                all.push(group?);
            }
        }
        PyTuple::new(py, all)
    }

    /// Relationships no single group can enforce.
    #[getter]
    fn cross_group_invariants<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyAny>> {
        slf.getattr("_cross_group")
    }

    /// Every name the registry can resolve.
    #[getter]
    fn names<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyFrozenSet>> {
        let mut all = Vec::new();
        for group in slf.getattr("groups")?.try_iter()? {
            all.extend(names_of(&group?)?);
        }
        PyFrozenSet::new(slf.py(), all)
    }

    /// Names still resolved only by a provisional group.
    fn provisional_names<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyFrozenSet>> {
        let mut owned = Vec::new();
        for group in slf.getattr("_owning")?.try_iter()? {
            owned.extend(names_of(&group?)?);
        }
        let mut held = Vec::new();
        for group in slf.getattr("_provisional")?.try_iter()? {
            held.extend(
                names_of(&group?)?
                    .into_iter()
                    .filter(|name| !owned.contains(name)),
            );
        }
        PyFrozenSet::new(slf.py(), held)
    }

    /// Add `group`, enforcing the collision rule.
    fn declare(slf: &Bound<'_, Self>, group: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = slf.py();
        let key = group.getattr("key")?;
        for declared in slf.getattr("groups")?.try_iter()? {
            if declared?.getattr("key")?.eq(&key)? {
                return Err(contract_error(
                    py,
                    "DuplicateConstantError",
                    format!("group {} is already declared", repr_of(&key)?),
                ));
            }
        }
        for invariant in group.getattr("invariants")?.try_iter()? {
            invariant?.call_method0("resolved_predicate")?;
        }
        if group.getattr("provisional")?.is_truthy()? {
            slf.getattr("_provisional")?
                .call_method1("append", (group,))?;
        } else {
            slf.call_method1("_reject_owning_collisions", (group,))?;
            slf.getattr("_owning")?.call_method1("append", (group,))?;
        }
        slf.call_method1("_log_displacements", (group,))?;
        Ok(())
    }

    fn _reject_owning_collisions(slf: &Bound<'_, Self>, group: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = slf.py();
        for declared in slf.getattr("_owning")?.try_iter()? {
            let declared = declared?;
            let shared = clash(&declared, group)?;
            if !shared.is_empty() {
                return Err(contract_error(
                    py,
                    "DuplicateConstantError",
                    format!(
                        "groups {} and {} both claim: {}",
                        repr_of(&declared.getattr("key")?)?,
                        repr_of(&group.getattr("key")?)?,
                        shared.join(", ")
                    ),
                ));
            }
        }
        Ok(())
    }

    fn _log_displacements(slf: &Bound<'_, Self>, group: &Bound<'_, PyAny>) -> PyResult<()> {
        let py = slf.py();
        let mut pairs: Vec<(Bound<'_, PyAny>, Bound<'_, PyAny>)> = Vec::new();
        if group.getattr("provisional")?.is_truthy()? {
            for owning in slf.getattr("_owning")?.try_iter()? {
                pairs.push((owning?, group.clone()));
            }
        } else {
            for held in slf.getattr("_provisional")?.try_iter()? {
                pairs.push((group.clone(), held?));
            }
        }
        for (owning, held) in pairs {
            let shared = clash(&owning, &held)?;
            if !shared.is_empty() {
                logger(py)?.call_method1(
                    "warning",
                    (
                        "constants: %d name(s) pass from provisional group %r to owner %r: %s",
                        shared.len(),
                        held.getattr("key")?,
                        owning.getattr("key")?,
                        shared.join(", "),
                    ),
                )?;
            }
        }
        Ok(())
    }

    /// Return the spec governing `name`; raise when nothing declares it.
    fn resolve<'py>(slf: &Bound<'py, Self>, name: &str) -> PyResult<Bound<'py, PyAny>> {
        for group in slf.getattr("groups")?.try_iter()? {
            let group = group?;
            if group.getattr("names")?.contains(name)? {
                return group.call_method1("spec", (name,));
            }
        }
        Err(contract_error(
            slf.py(),
            "UnknownConstantError",
            format!("no declared group owns constant {}", python_str_repr(name)),
        ))
    }

    /// Every declared constant's default, owning groups winning.
    fn defaults<'py>(slf: &Bound<'py, Self>) -> PyResult<Bound<'py, PyDict>> {
        let merged = PyDict::new(slf.py());
        let groups: Vec<Bound<'py, PyAny>> = slf
            .getattr("groups")?
            .try_iter()?
            .collect::<PyResult<_>>()?;
        for group in groups.iter().rev() {
            merged.update(
                group
                    .call_method0("defaults")?
                    .cast::<PyDict>()?
                    .as_mapping(),
            )?;
        }
        Ok(merged)
    }

    /// Read a stored string as `name`'s declared shape, fail-closed on the name.
    fn coerce<'py>(
        slf: &Bound<'py, Self>,
        name: &str,
        raw: Option<&str>,
    ) -> PyResult<Bound<'py, PyAny>> {
        slf.call_method1("resolve", (name,))?
            .call_method1("coerce", (raw,))
    }

    /// Read and check one stored value for `name`; raise if it is not admissible.
    fn validate_value<'py>(
        slf: &Bound<'py, Self>,
        name: &str,
        raw: Option<&str>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let spec = slf.call_method1("resolve", (name,))?;
        let coerced = spec.call_method1("coerce", (raw,))?;
        if coerced.is_none() {
            return Ok(coerced);
        }
        spec.call_method1("validate_value", (coerced,))
    }

    /// Every value that its own descriptor refuses.
    fn _value_violations<'py>(
        slf: &Bound<'py, Self>,
        values: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyList>> {
        let py = slf.py();
        let found = PyList::empty(py);
        for item in values.call_method0("items")?.try_iter()? {
            let (name, value): (Bound<'py, PyAny>, Bound<'py, PyAny>) = item?.extract()?;
            let spec = match slf.call_method1("resolve", (&name,)) {
                Ok(spec) => spec,
                Err(error) if is_error(py, &error, "UnknownConstantError")? => continue,
                Err(error) => return Err(error),
            };
            match spec.call_method1("validate_value", (value,)) {
                Ok(_) => {}
                Err(error) if is_error(py, &error, "ConstantValueError")? => {
                    let fields = PyTuple::new(py, [&name])?;
                    let message = error.value(py).str()?.to_string();
                    let key = format!("value.{}", name.str()?);
                    found.append(super::config::violation(
                        py,
                        &key,
                        fields.as_any(),
                        &message,
                    )?)?;
                }
                Err(error) => return Err(error),
            }
        }
        Ok(found)
    }

    /// Return every rule `values` break: own bounds first, then relationships.
    fn check<'py>(
        slf: &Bound<'py, Self>,
        values: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let py = slf.py();
        let mut violations: Vec<Bound<'py, PyAny>> = slf
            .call_method1("_value_violations", (values,))?
            .try_iter()?
            .collect::<PyResult<_>>()?;
        for group in slf.getattr("groups")?.try_iter()? {
            for violation in group?.call_method1("check", (values,))?.try_iter()? {
                violations.push(violation?);
            }
        }
        for invariant in slf.getattr("_cross_group")?.try_iter()? {
            let violation = invariant?.call_method1("check", (values,))?;
            if !violation.is_none() {
                violations.push(violation);
            }
        }
        let mut seen: Vec<String> = Vec::new();
        let mut unique = Vec::new();
        for violation in violations {
            let key: String = violation.getattr("key")?.extract()?;
            if !seen.contains(&key) {
                seen.push(key);
                unique.push(violation);
            }
        }
        PyTuple::new(py, unique)
    }

    /// Return one message per rule `values` break.
    fn validate<'py>(
        slf: &Bound<'py, Self>,
        values: &Bound<'py, PyAny>,
    ) -> PyResult<Bound<'py, PyTuple>> {
        let mut messages = Vec::new();
        for violation in slf.call_method1("check", (values,))?.try_iter()? {
            messages.push(violation?.getattr("message")?);
        }
        PyTuple::new(slf.py(), messages)
    }

    /// Return `values` made acceptable, plus the names that were reset.
    fn repair<'py>(
        slf: &Bound<'py, Self>,
        values: &Bound<'py, PyAny>,
    ) -> PyResult<(Bound<'py, PyDict>, Bound<'py, PyTuple>)> {
        let py = slf.py();
        let working = py
            .get_type::<PyDict>()
            .call1((values,))?
            .cast_into::<PyDict>()?;
        let mut reset: Vec<String> = Vec::new();
        let rounds = working.len() + 1;
        let mut converged = false;
        for _ in 0..rounds {
            let violations = slf
                .call_method1("check", (&working,))?
                .cast_into::<PyTuple>()?;
            if violations.is_empty() {
                converged = true;
                break;
            }
            let first = violations.get_item(0)?;
            let offender = slf.call_method1("_first_deviating_field", (&first, &working))?;
            if offender.is_none() {
                return Err(contract_error(
                    py,
                    "ConfigContractError",
                    format!(
                        "defaults themselves break {}: {}",
                        repr_of(&first.getattr("key")?)?,
                        first.getattr("message")?.str()?
                    ),
                ));
            }
            let default = slf
                .call_method1("resolve", (&offender,))?
                .getattr("default")?;
            working.set_item(&offender, default)?;
            reset.push(offender.extract()?);
        }
        if !converged {
            return Err(contract_error(
                py,
                "ConfigContractError",
                "value repair did not converge".to_string(),
            ));
        }
        if !reset.is_empty() {
            logger(py)?.call_method1(
                "warning",
                (
                    "constants: %d value(s) reset to their defaults to satisfy relationships: %s",
                    reset.len(),
                    reset.join(", "),
                ),
            )?;
        }
        Ok((working, PyTuple::new(py, reset)?))
    }

    fn _first_deviating_field<'py>(
        slf: &Bound<'py, Self>,
        violation: &Bound<'py, PyAny>,
        values: &Bound<'py, PyAny>,
    ) -> PyResult<Option<Bound<'py, PyAny>>> {
        for field in violation.getattr("fields")?.try_iter()? {
            let field = field?;
            let default = slf.call_method1("resolve", (&field,))?.getattr("default")?;
            if values.get_item(&field)?.ne(default)? {
                return Ok(Some(field));
            }
        }
        Ok(None)
    }
}

pub(super) fn register(rs: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = rs.py();
    let module = crate::surface::namespace::module(rs, MODULE)?;
    module.add("ConstantGroup", py.get_type::<PyConstantGroup>())?;
    module.add("ConstantsRegistry", py.get_type::<PyConstantsRegistry>())?;
    Ok(())
}
