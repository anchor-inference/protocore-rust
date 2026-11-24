// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a model class answers about itself, without an instance in hand.
//!
//! A caller reads a model rather than a value of one when it wants to know what
//! the type declares: which fields there are, which of them it must supply, what
//! each is annotated as, and what a document of the whole thing looks like. A
//! class written in Python carries that in its own declaration; an extension
//! type has none to read, so the declarations are carried here, generated from
//! the modules that make them into [`crate::types::model_catalog`].
//!
//! The annotation is stored as the text it was written as and resolved to the
//! type itself on demand, in the namespace of the module that declared it — so a
//! caller comparing against `str`, or handing the annotation to a validator,
//! gets the same object the reference would hand it.

use std::ffi::CString;
use std::sync::OnceLock;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFrozenSet, PyList, PyModule, PySet, PyString, PyTuple, PyType};
use serde::Serialize;
use serde_json::Value;

use crate::types::model_catalog::{ANNOTATIONS, ENUMS, MODELS, MODULES, SERIALIZED, SHARED};
use crate::types::pydantic::{dump_value, json_from_py, json_to_py, pydantic_validation_error};

/// One field a model declares.
pub(crate) struct FieldSpec {
    pub name: &'static str,
    pub annotation: &'static str,
    pub required: bool,
    pub description: Option<&'static str>,
    /// The default as the expression the field states it with; absent where the
    /// field states none and builds one per value instead.
    pub default: Option<&'static str>,
    /// `Field(default_factory=...)` as the expression the field states it
    /// with, read in the declaring module's namespace.
    pub factory: Option<&'static str>,
    /// `Field(exclude=True)`: the field is never in a dump.
    pub exclude: bool,
    /// The constraint objects the annotation carries, as expressions.
    pub metadata: &'static [&'static str],
}

/// One model, its fields and the schema of a document of it.
pub(crate) struct ModelSpec {
    pub name: &'static str,
    /// The module that declares it, whose namespace resolves its annotations.
    pub module: &'static str,
    /// The class's own schema, without the definitions it refers to; empty
    /// when the reference cannot describe the class.
    pub definition: &'static str,
    /// What the reference raises when asked for the schema of a class it
    /// cannot describe (a field holding a callable or an arbitrary type).
    pub schema_error: Option<&'static str>,
    /// Every model and enumeration the schema names, transitively, sorted.
    pub deps: &'static [&'static str],
    /// The same for the schema of a dump (`mode="serialization"`), where it
    /// names others.
    pub ser_deps: Option<&'static [&'static str]>,
    /// The class's `model_config["extra"]` (`None`: Pydantic's default,
    /// `"ignore"`).
    pub extra: Option<&'static str>,
    /// The fields a `mode="before"` field validator of the class reads, in
    /// the order the validators name them.
    pub before: &'static [&'static str],
    /// The fields a `mode="after"` field validator of the class reads, in
    /// the order the validators name them.
    pub after: &'static [&'static str],
    /// The class's own `model_config`, as the JSON text of the mapping in
    /// the order the reference states it.
    pub config: &'static str,
    /// Whether the class declares a model validator (its own checks of the
    /// whole document, after its fields).
    pub checked: bool,
    pub fields: &'static [FieldSpec],
}

/// One enumeration, or one other definition a schema refers to.
pub(crate) struct DefinitionSpec {
    pub name: &'static str,
    pub definition: &'static str,
}

/// What one class states about itself, in the order its body states it.
pub(crate) struct ClassAnnotations {
    /// The module that declares the class, which is where a reader resolves
    /// the annotations written in it.
    pub module: &'static str,
    pub name: &'static str,
    /// Each name and the text it is annotated with, as the module wrote it.
    pub entries: &'static [(&'static str, &'static str)],
}

/// Give every extension type the annotations its class states.
///
/// A class states its shape in its annotations, and a caller reads that back
/// without holding an instance: `typing.get_type_hints` does, a framework
/// deciding how to build a request body does, and so does anything walking a
/// declared shape. A class written in Python carries them because the
/// interpreter builds them out of the class body. An extension type has no
/// class body to build them from, so they are carried in the catalog and
/// written onto the type here, in the order and the spelling the declaring
/// module wrote them.
pub(crate) fn declare_annotations(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    declare_within(module)?;
    let modules = py.import("sys")?.getattr("modules")?;
    // A copy: emulating a dataclass imports `dataclasses`, which may add to
    // `sys.modules` while it is walked.
    let listed: Vec<_> = modules.cast::<PyDict>()?.iter().collect();
    for (name, published) in listed {
        let Ok(dotted) = name.extract::<String>() else {
            continue;
        };
        if !dotted.starts_with("protocore._rs") {
            continue;
        }
        if let Ok(inner) = published.cast::<PyModule>() {
            declare_within(inner)?;
        }
    }
    Ok(())
}

/// Annotate every class one module publishes that the catalog declares.
fn declare_within(module: &Bound<'_, PyModule>) -> PyResult<()> {
    let py = module.py();
    let published: Vec<_> = module.dict().values().iter().collect();
    for value in published {
        let Ok(class) = value.cast::<PyType>() else {
            continue;
        };
        let Ok(owner) = class
            .getattr("__module__")
            .and_then(|v| v.extract::<String>())
        else {
            continue;
        };
        let Ok(name) = class
            .getattr("__name__")
            .and_then(|v| v.extract::<String>())
        else {
            continue;
        };
        if let Some(stated) = ANNOTATIONS
            .iter()
            .find(|spec| spec.module == owner && spec.name == name)
        {
            let annotations = PyDict::new(py);
            for (field, annotation) in stated.entries {
                annotations.set_item(field, annotation)?;
            }
            class.setattr("__annotations__", annotations)?;
        }
        // After the annotations: a dataclass field's type is its annotation.
        crate::types::dataclass::emulate(class, &owner, &name)?;
    }
    Ok(())
}

fn model(name: &str) -> Option<&'static ModelSpec> {
    MODELS.iter().find(|spec| spec.name == name)
}

fn definition_of(name: &str) -> Option<&'static str> {
    if let Some(spec) = SHARED.iter().find(|spec| spec.name == name) {
        return Some(spec.definition);
    }
    if let Some(spec) = model(name).filter(|spec| spec.schema_error.is_none()) {
        return Some(spec.definition);
    }
    ENUMS
        .iter()
        .find(|spec| spec.name == name)
        .map(|spec| spec.definition)
}

/// The definition `name` has in a schema of `mode` (`"validation"` or
/// `"serialization"`).
fn definition_in(name: &str, mode: &str) -> Option<&'static str> {
    if mode == "serialization"
        && let Some(spec) = SERIALIZED.iter().find(|spec| spec.name == name)
    {
        return Some(spec.definition);
    }
    definition_of(name)
}

fn parse(text: &str) -> PyResult<Value> {
    serde_json::from_str(text).map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))
}

/// What `model_json_schema` was asked: the schema of an input or of a dump,
/// and the template its references are written with.
pub(crate) struct SchemaRequest {
    /// `"validation"` or `"serialization"`.
    pub mode: String,
    /// `ref_template`, with `{model}` where the definition's name goes.
    pub ref_template: String,
}

impl Default for SchemaRequest {
    fn default() -> Self {
        SchemaRequest {
            mode: "validation".to_string(),
            ref_template: "#/$defs/{model}".to_string(),
        }
    }
}

impl SchemaRequest {
    /// The request `model_json_schema(by_alias, ref_template,
    /// schema_generator, mode)` makes, positional or by keyword.
    pub(crate) fn read(
        args: &Bound<'_, PyTuple>,
        kwargs: Option<&Bound<'_, PyDict>>,
    ) -> PyResult<SchemaRequest> {
        let mut request = SchemaRequest::default();
        let named = ["by_alias", "ref_template", "schema_generator", "mode"];
        let mut given: Vec<(String, Bound<'_, PyAny>)> = Vec::new();
        if args.len() > named.len() {
            return Err(pyo3::exceptions::PyTypeError::new_err(format!(
                "model_json_schema() takes from 1 to 5 positional arguments but {} were given",
                args.len() + 1
            )));
        }
        for (index, value) in args.iter().enumerate() {
            given.push((named[index].to_string(), value));
        }
        if let Some(kwargs) = kwargs {
            for (key, value) in kwargs.iter() {
                given.push((key.extract::<String>()?, value));
            }
        }
        for (key, value) in given {
            match key.as_str() {
                "mode" => {
                    let mode: String = value.extract()?;
                    if mode != "validation" && mode != "serialization" {
                        return Err(pyo3::exceptions::PyValueError::new_err(format!(
                            "mode must be 'validation' or 'serialization', not {mode:?}"
                        )));
                    }
                    request.mode = mode;
                }
                "ref_template" => request.ref_template = value.extract()?,
                _ => {}
            }
        }
        Ok(request)
    }
}

/// `value` with each `#/$defs/<name>` reference written with `template`.
fn templated(value: &mut Value, template: &str) {
    protocore::exec::stack::deep(|| match value {
        Value::Object(map) => {
            for (key, item) in map.iter_mut() {
                if key == "$ref"
                    && let Value::String(reference) = item
                    && let Some(name) = reference.strip_prefix("#/$defs/")
                {
                    *reference = template.replace("{model}", name);
                    continue;
                }
                templated(item, template);
            }
        }
        Value::Array(items) => {
            for item in items {
                templated(item, template);
            }
        }
        _ => {}
    })
}

/// The schema of a document of one model, definitions and all.
pub(crate) fn json_schema(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    json_schema_for(py, name, &SchemaRequest::default())
}

/// The schema of one model as `request` asks for it.
pub(crate) fn json_schema_for(
    py: Python<'_>,
    name: &str,
    request: &SchemaRequest,
) -> PyResult<Py<PyAny>> {
    let Some(spec) = model(name) else {
        return Err(pyo3::exceptions::PyKeyError::new_err(name.to_string()));
    };
    let mode = request.mode.as_str();
    let dumped = SERIALIZED.iter().find(|entry| entry.name == spec.name);
    // A field the schema of an input cannot describe (a callable) may be one a
    // dump leaves out or writes otherwise.
    if let Some(error) = spec.schema_error
        && (mode != "serialization" || dumped.is_none())
    {
        let kind = py
            .import("pydantic.errors")?
            .getattr("PydanticInvalidForJsonSchema")?;
        return Err(PyErr::from_value(kind.call1((error,))?));
    }
    let (definition, deps) = match mode {
        "serialization" => (
            dumped.map_or(spec.definition, |entry| entry.definition),
            spec.ser_deps.unwrap_or(spec.deps),
        ),
        _ => (spec.definition, spec.deps),
    };
    let mut body = parse(definition)?;
    let plain = request.ref_template == "#/$defs/{model}";
    if deps.is_empty() {
        if !plain {
            templated(&mut body, &request.ref_template);
        }
        return json_to_py(py, &body);
    }
    // The definitions come first, the way the reference writes them out.
    let mut out = serde_json::Map::new();
    let mut defs = serde_json::Map::new();
    for dep in deps {
        let Some(text) = definition_in(dep, mode) else {
            return Err(pyo3::exceptions::PyKeyError::new_err((*dep).to_string()));
        };
        defs.insert((*dep).to_string(), parse(text)?);
    }
    out.insert("$defs".into(), Value::Object(defs));
    if let Value::Object(map) = body {
        for (key, value) in map {
            out.insert(key, value);
        }
    }
    let mut out = Value::Object(out);
    if !plain {
        templated(&mut out, &request.ref_template);
    }
    json_to_py(py, &out)
}

/// The definitions a set of named models pulls in, themselves included.
///
/// A schema built somewhere other than from a catalog entry still refers to
/// these by name, and a reference only resolves beside the thing it names.
pub(crate) fn definitions_for(roots: &[&str]) -> PyResult<serde_json::Map<String, Value>> {
    let mut wanted: Vec<String> = Vec::new();
    let mut queue: Vec<String> = roots.iter().map(|name| (*name).to_string()).collect();
    while let Some(name) = queue.pop() {
        if wanted.contains(&name) {
            continue;
        }
        wanted.push(name.clone());
        if let Some(spec) = model(&name) {
            queue.extend(spec.deps.iter().map(|dep| (*dep).to_string()));
        }
    }
    wanted.sort();
    let mut out = serde_json::Map::new();
    for name in wanted {
        let Some(text) = definition_of(&name) else {
            return Err(pyo3::exceptions::PyKeyError::new_err(name));
        };
        out.insert(name, parse(text)?);
    }
    Ok(out)
}

/// The catalog's own spelling of a name, when the name is one of its models.
pub(crate) fn model_name(name: &str) -> Option<&'static str> {
    model(name).map(|spec| spec.name)
}

/// One value as the Python literal that states it.
///
/// A caller reading a field's default is reading a value, not a document, so a
/// sequence the field types as a tuple comes back as a tuple and the three
/// spellings JSON and Python disagree on come back in Python's.
pub(crate) fn python_literal(value: &Value, as_tuple: bool) -> String {
    protocore::exec::stack::deep(|| match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(_) => protocore::json_utils::marker::text(value),
        Value::Array(items) => {
            let inner: Vec<String> = items.iter().map(|i| python_literal(i, false)).collect();
            if as_tuple {
                match inner.len() {
                    0 => "()".to_string(),
                    1 => format!("({},)", inner[0]),
                    _ => format!("({})", inner.join(", ")),
                }
            } else {
                format!("[{}]", inner.join(", "))
            }
        }
        Value::Object(entries) => {
            let inner: Vec<String> = entries
                .iter()
                .map(|(key, item)| {
                    format!(
                        "{}: {}",
                        python_literal(&Value::String(key.clone()), false),
                        python_literal(item, false)
                    )
                })
                .collect();
            format!("{{{}}}", inner.join(", "))
        }
    })
}

/// The schema of a model with every reference written out where it is used.
///
/// A schema that names its definitions is only readable beside them, and a host
/// that embeds one model's schema inside a larger document — an HTTP service
/// describing a response body — puts it somewhere those names do not resolve.
/// Written out, it says the same thing wherever it lands.
pub(crate) fn inlined_json_schema(py: Python<'_>, name: &str) -> PyResult<Py<PyAny>> {
    let Some(spec) = model(name) else {
        return Err(pyo3::exceptions::PyKeyError::new_err(name.to_string()));
    };
    let mut body = parse(spec.definition)?;
    inline_refs(&mut body, 0)?;
    json_to_py(py, &body)
}

fn inline_refs(value: &mut Value, depth: usize) -> PyResult<()> {
    if depth > 32 {
        return Ok(());
    }
    match value {
        Value::Object(map) => {
            if let Some(Value::String(reference)) = map.get("$ref") {
                let name = reference.rsplit('/').next().unwrap_or_default().to_string();
                let Some(text) = definition_of(&name) else {
                    return Err(pyo3::exceptions::PyKeyError::new_err(name));
                };
                let mut resolved = parse(text)?;
                inline_refs(&mut resolved, depth + 1)?;
                map.remove("$ref");
                if let Value::Object(fields) = resolved {
                    for (key, item) in fields {
                        map.entry(key).or_insert(item);
                    }
                }
                return Ok(());
            }
            for (_, item) in map.iter_mut() {
                inline_refs(item, depth + 1)?;
            }
        }
        Value::Array(items) => {
            for item in items {
                inline_refs(item, depth + 1)?;
            }
        }
        _ => {}
    }
    Ok(())
}

/// What one model declares, in the order it declared it: one dictionary of
/// `FieldInfo` per model, built on first use and handed out after, as a
/// Pydantic class hands out its own `model_fields`.
pub(crate) fn declared_fields(py: Python<'_>, name: &str) -> PyResult<Py<PyDict>> {
    static BUILT: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();
    let built = BUILT.get_or_init(py, || PyDict::new(py).unbind()).bind(py);
    if let Some(known) = built.get_item(name)? {
        return Ok(known.cast_into::<PyDict>()?.unbind());
    }
    let made = build_declared_fields(py, name)?;
    built.set_item(name, made.bind(py))?;
    Ok(made)
}

/// The class's `model_config`, the mapping the reference states, a new
/// mapping for each class (Pydantic gives every class one of its own).
pub(crate) fn declared_config(py: Python<'_>, name: &str) -> PyResult<Py<PyDict>> {
    let Some(spec) = model(name) else {
        return Err(pyo3::exceptions::PyKeyError::new_err(name.to_string()));
    };
    let parsed: serde_json::Value = serde_json::from_str(spec.config)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    Ok(crate::types::pydantic::json_to_py(py, &parsed)?
        .into_bound(py)
        .cast_into::<PyDict>()?
        .unbind())
}

fn build_declared_fields(py: Python<'_>, name: &str) -> PyResult<Py<PyDict>> {
    let Some(spec) = model(name) else {
        return Err(pyo3::exceptions::PyKeyError::new_err(name.to_string()));
    };
    let out = PyDict::new(py);
    for field in spec.fields {
        out.set_item(
            field.name,
            Py::new(
                py,
                PyFieldInfo {
                    annotation: field.annotation.to_string(),
                    module: spec.module.to_string(),
                    required: field.required,
                    description: field.description.map(str::to_string),
                    default: field.default.map(str::to_string),
                    factory: field.factory.map(str::to_string),
                    metadata: field.metadata.iter().map(|m| (*m).to_string()).collect(),
                    resolved: OnceLock::new(),
                    rebuilt: OnceLock::new(),
                    fallback: OnceLock::new(),
                    made_by: OnceLock::new(),
                    assigned: protocore::exec::lock::LevelLock::new(
                        protocore::exec::lock::Level::Cell,
                        Assigned::default(),
                    ),
                },
            )?,
        )?;
    }
    Ok(out.unbind())
}

/// A model's own content with the named fields replaced.
///
/// The update is written into the document the model dumps to and read back as
/// the model. The reference writes an update straight into the instance without
/// checking it; a native model has typed storage and nowhere to keep a value
/// that is not of the field's type, so a value of the wrong shape is refused
/// here where the reference would keep it. A value of the right shape — a model
/// instance included — reads back the same on both.
pub(crate) fn rewritten<T: Serialize>(
    py: Python<'_>,
    title: &str,
    inner: &T,
    update: Option<&Bound<'_, PyDict>>,
) -> PyResult<Value> {
    let mut payload = dump_value(inner)?;
    let Some(update) = update else {
        return Ok(payload);
    };
    let Some(map) = payload.as_object_mut() else {
        return Err(pydantic_validation_error(
            py,
            title,
            "model is not an object",
        ));
    };
    for (key, value) in update.iter() {
        map.insert(key.extract::<String>()?, json_from_py(&value)?);
    }
    Ok(payload)
}

/// What a model says about one of its fields.
#[pyclass(frozen, name = "FieldInfo", module = "protocore._rs.model_meta")]
pub(crate) struct PyFieldInfo {
    annotation: String,
    module: String,
    required: bool,
    description: Option<String>,
    default: Option<String>,
    factory: Option<String>,
    metadata: Vec<String>,
    resolved: OnceLock<Py<PyAny>>,
    rebuilt: OnceLock<Py<PyAny>>,
    fallback: OnceLock<Py<PyAny>>,
    made_by: OnceLock<Py<PyAny>>,
    /// A default (or default factory) a caller assigned in place of the
    /// catalog's (`model_fields[name].default = value`), which
    /// `model_rebuild(force=True)` makes the class's (`model_api`).
    assigned: protocore::exec::lock::LevelLock<Assigned>,
}

/// What a caller assigned to a field's `default` and `default_factory`.
#[derive(Default)]
struct Assigned {
    default: Option<Py<PyAny>>,
    factory: Option<Py<PyAny>>,
}

/// A default a field's `FieldInfo` states other than the one the catalog
/// declares.
pub(crate) enum ChangedDefault {
    Value(Py<PyAny>),
    Factory(Py<PyAny>),
}

/// The default `info` (the `FieldInfo` the class's `model_fields` holds for
/// `field` of `model`) states, where it is not the catalog's: another
/// factory, or a value of another type or another value.
pub(crate) fn changed_default(
    py: Python<'_>,
    model: &str,
    field: &str,
    info: &Bound<'_, PyAny>,
) -> PyResult<Option<ChangedDefault>> {
    let declared = declared_fields(py, model)?;
    let catalog = declared
        .bind(py)
        .get_item(field)?
        .and_then(|found| found.cast_into::<PyFieldInfo>().ok());
    let (default, factory) = match &catalog {
        Some(catalog) => (
            catalog.get().catalog_default(py)?,
            catalog.get().catalog_factory(py)?,
        ),
        None => (None, None),
    };
    let stated_factory = info.getattr("default_factory")?;
    if !stated_factory.is_none() {
        return Ok(match factory {
            Some(factory) if factory.bind(py).is(&stated_factory) => None,
            _ => Some(ChangedDefault::Factory(stated_factory.unbind())),
        });
    }
    let stated = info.getattr("default")?;
    let undefined = py.import("pydantic_core")?.getattr("PydanticUndefined")?;
    if stated.is(&undefined) {
        return Ok(None);
    }
    Ok(match default {
        Some(default)
            if factory.is_none()
                && default.bind(py).get_type().is(stated.get_type())
                && default.bind(py).eq(&stated)? =>
        {
            None
        }
        _ => Some(ChangedDefault::Value(stated.unbind())),
    })
}

/// The return type of the computed field `field` of `model`.
pub(crate) fn computed_return<'py>(
    py: Python<'py>,
    model: &str,
    field: &str,
) -> PyResult<Bound<'py, PyAny>> {
    match COMPUTED_MEMBERS
        .iter()
        .find(|(owner, name, _)| *owner == model && *name == field)
    {
        Some((_, _, enumeration)) => {
            let module = model_spec_module(model).unwrap_or_default();
            self::enumeration(py, enumeration, module)
        }
        None => Ok(py.import("typing")?.getattr("Any")?),
    }
}

/// Whether `factory` takes the validated data, as the installed Pydantic
/// decides it (one parameter without a default); a Pydantic too old to pass
/// data to a factory never does.
fn takes_data(py: Python<'_>, factory: &Bound<'_, PyAny>) -> PyResult<bool> {
    match py
        .import("pydantic._internal._fields")
        .and_then(|m| m.getattr("takes_validated_data_argument"))
    {
        Ok(decide) => decide.call1((factory,))?.extract(),
        Err(_) => Ok(false),
    }
}

/// The namespace a default factory is read in: the shared one, then every
/// name of the declaring module, its private helpers included (a factory is
/// often one, `_utcnow_ms`).
pub(crate) fn factory_namespace<'py>(
    py: Python<'py>,
    module: &str,
) -> PyResult<Bound<'py, PyDict>> {
    let ns = namespace(py, module)?;
    ns.update(py.import(module)?.dict().as_mapping())?;
    Ok(ns)
}

/// The namespace an annotation is read in: the vocabulary every contract shares,
/// then the names the declaring module adds, then the spellings a typing
/// expression uses whatever a module happens to bind them to.
fn namespace<'py>(py: Python<'py>, module: &str) -> PyResult<Bound<'py, PyDict>> {
    let ns = PyDict::new(py);
    ns.set_item("__builtins__", py.import("builtins")?)?;
    // Every contract module, then the declaring one last, so a name it binds
    // for itself wins over the same name anywhere else.
    for name in MODULES.iter().copied().chain(std::iter::once(module)) {
        let Ok(imported) = py.import(name) else {
            continue;
        };
        for (key, value) in imported.dict().iter() {
            let key: String = key.extract()?;
            if key.starts_with('_') {
                continue;
            }
            ns.set_item(key, value)?;
        }
    }
    let typing = py.import("typing")?;
    for name in ["Annotated", "Any", "Literal", "Optional", "Union"] {
        ns.set_item(name, typing.getattr(name)?)?;
    }
    let abc = py.import("collections.abc")?;
    for name in ["Sequence", "Mapping", "Iterable"] {
        ns.set_item(name, abc.getattr(name)?)?;
    }
    ns.set_item("datetime", py.import("datetime")?.getattr("datetime")?)?;
    Ok(ns)
}

/// The namespace a rebuilt annotation is read in: the above, plus the names for
/// the constraint objects an annotation carries.
fn constrained_namespace<'py>(py: Python<'py>, module: &str) -> PyResult<Bound<'py, PyDict>> {
    let ns = namespace(py, module)?;
    let annotated_types = py.import("annotated_types")?;
    for name in ["Ge", "Gt", "Le", "Lt", "MinLen", "MaxLen", "MultipleOf"] {
        ns.set_item(name, annotated_types.getattr(name)?)?;
    }
    let pydantic = py.import("pydantic")?;
    ns.set_item("Strict", pydantic.getattr("Strict")?)?;
    // The general-metadata carrier a text pattern travels on; the public
    // constraint type takes the same keyword and enforces the same thing.
    let general = py
        .import("pydantic._internal._fields")
        .and_then(|m| m.getattr("pydantic_general_metadata"))
        .or_else(|_| pydantic.getattr("StringConstraints"))?;
    ns.set_item("_general", general)?;
    Ok(ns)
}

pub(crate) fn evaluate(
    py: Python<'_>,
    ns: &Bound<'_, PyDict>,
    expression: &str,
) -> PyResult<Py<PyAny>> {
    let code = CString::new(expression)
        .map_err(|e| pyo3::exceptions::PyValueError::new_err(e.to_string()))?;
    Ok(py.eval(code.as_c_str(), Some(ns), None)?.unbind())
}

impl PyFieldInfo {
    /// Run `f` on what a caller assigned.
    fn assigned<R>(&self, f: impl FnOnce(&mut Assigned) -> R) -> R {
        self.assigned.with(f)
    }

    /// The default the catalog declares, read in the namespace the
    /// annotation is (a member of an enumeration comes back as that member,
    /// a tuple as a tuple); `None` for a field that states none.
    pub(crate) fn catalog_default(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let Some(expression) = &self.default else {
            return Ok(None);
        };
        if let Some(cached) = self.fallback.get() {
            return Ok(Some(cached.clone_ref(py)));
        }
        let ns = namespace(py, &self.module)?;
        let value = evaluate(py, &ns, expression)?;
        let value = self.shared_text(py, value)?;
        let _ = self.fallback.set(value.clone_ref(py));
        Ok(Some(value))
    }

    /// The default of a `Literal` field that is text which is not a name
    /// (`"one-at-a-time"`), as the pin's class body holds it: one constant
    /// of that body, which two fields stating the same text share and which
    /// is not the literal's own argument (the compiler interns only the
    /// text that is a name, and the argument is another constant). A new
    /// string, once per module and text.
    fn shared_text(&self, py: Python<'_>, value: Py<PyAny>) -> PyResult<Py<PyAny>> {
        if !self.annotation.starts_with("Literal[") {
            return Ok(value);
        }
        let Ok(text) = value.bind(py).cast_exact::<PyString>() else {
            return Ok(value);
        };
        let text = text.to_str()?;
        if text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
            return Ok(value);
        }
        static KNOWN: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();
        let known = KNOWN.get_or_init(py, || PyDict::new(py).unbind()).bind(py);
        let key = (self.module.as_str(), text);
        if let Some(found) = known.get_item(key)? {
            return Ok(found.unbind());
        }
        let fresh = PyString::new(py, text).into_any();
        known.set_item(key, &fresh)?;
        Ok(fresh.unbind())
    }

    /// What a caller who leaves the field out gets by the catalog's
    /// declaration alone (a factory's value made now, or a copy of the
    /// default); `None` for a field the catalog declares required.
    pub(crate) fn catalog_resolve(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        if let Some(factory) = self.catalog_factory(py)? {
            let factory = factory.bind(py);
            if takes_data(py, factory)? {
                return Ok(Some(factory.call1((PyDict::new(py),))?.unbind()));
            }
            return Ok(Some(factory.call0()?.unbind()));
        }
        let Some(default) = self.catalog_default(py)? else {
            return Ok(None);
        };
        Ok(Some(
            py.import("pydantic._internal._utils")?
                .getattr("smart_deepcopy")?
                .call1((default,))?
                .unbind(),
        ))
    }

    /// The default factory the catalog declares, if it declares one.
    pub(crate) fn catalog_factory(&self, py: Python<'_>) -> PyResult<Option<Py<PyAny>>> {
        let Some(expression) = &self.factory else {
            return Ok(None);
        };
        if let Some(cached) = self.made_by.get() {
            return Ok(Some(cached.clone_ref(py)));
        }
        let ns = factory_namespace(py, &self.module)?;
        let value = evaluate(py, &ns, expression)?;
        let _ = self.made_by.set(value.clone_ref(py));
        Ok(Some(value))
    }

    /// Whether the field has no default, as it states it now (a default
    /// or factory a caller assigned counts), as `FieldInfo.is_required`.
    fn stated_required(&self, py: Python<'_>) -> PyResult<bool> {
        if !self.default_factory(py)?.is_none(py) {
            return Ok(false);
        }
        let undefined = py.import("pydantic_core")?.getattr("PydanticUndefined")?;
        Ok(self.default_value(py)?.bind(py).is(&undefined))
    }
}

#[pymethods]
impl PyFieldInfo {
    /// The annotation as the type itself.
    ///
    /// A caller asks a field what it holds in order to check a value against it
    /// or to compare it with a type it knows, so the answer is the type — read
    /// in the namespace of the module that wrote the annotation, which is what
    /// makes a name in it mean what it meant there.
    #[getter]
    fn annotation(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(cached) = self.resolved.get() {
            return Ok(cached.clone_ref(py));
        }
        let value = resolved_annotation(py, &self.module, &self.annotation)?;
        let _ = self.resolved.set(value.clone_ref(py));
        Ok(value)
    }

    /// The annotation exactly as the module wrote it.
    #[getter]
    fn annotation_text(&self) -> &str {
        &self.annotation
    }

    /// The annotation with the constraints it carries put back on it.
    ///
    /// This is the whole of what the field accepts, so a caller checking a
    /// value it was handed — an override for one of these fields, say — has one
    /// thing to check against rather than a type and a list of bounds beside it.
    fn rebuild_annotation(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if self.metadata.is_empty() {
            return self.annotation(py);
        }
        if let Some(cached) = self.rebuilt.get() {
            return Ok(cached.clone_ref(py));
        }
        let ns = constrained_namespace(py, &self.module)?;
        let expression = format!(
            "Annotated[{}, {}]",
            self.annotation,
            self.metadata.join(", ")
        );
        let value = evaluate(py, &ns, &expression)?;
        let _ = self.rebuilt.set(value.clone_ref(py));
        Ok(value)
    }

    /// The operator-facing description the field states, if it states one.
    #[getter]
    fn description(&self) -> Option<&str> {
        self.description.as_deref()
    }

    /// The value a caller gets by leaving the field out.
    ///
    /// Read in the same namespace the annotation is, so a default written as a
    /// member of an enumeration comes back as that member and one written as a
    /// tuple comes back as a tuple, rather than as whatever JSON would flatten
    /// each to. A field that states no default has none to report, and says so
    /// with the same sentinel the reference reports.
    #[getter(default)]
    fn default_value(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(assigned) = self.assigned(|a| a.default.as_ref().map(|d| d.clone_ref(py))) {
            return Ok(assigned);
        }
        match self.catalog_default(py)? {
            Some(value) => Ok(value),
            None => Ok(py
                .import("pydantic_core")?
                .getattr("PydanticUndefined")?
                .unbind()),
        }
    }

    /// `info.default = value`: the field states another default, which
    /// `model_rebuild(force=True)` makes the class's.
    #[setter(default)]
    fn set_default_value(&self, value: &Bound<'_, PyAny>) -> PyResult<()> {
        // `None` is a default like any other (`info.default = None`); a
        // deletion is refused by the interpreter before it gets here.
        let replaced = self.assigned(|a| a.default.replace(value.clone().unbind()));
        drop(replaced);
        Ok(())
    }

    /// `info.default_factory = factory` (`None` for none).
    #[setter(default_factory)]
    fn set_default_factory(&self, value: &Bound<'_, PyAny>) -> PyResult<()> {
        let replaced = self.assigned(|a| a.factory.replace(value.clone().unbind()));
        drop(replaced);
        Ok(())
    }

    /// The callable that builds the value of a caller who leaves the field
    /// out, where the field builds one per value; `None` otherwise.
    #[getter]
    fn default_factory(&self, py: Python<'_>) -> PyResult<Py<PyAny>> {
        if let Some(assigned) = self.assigned(|a| a.factory.as_ref().map(|f| f.clone_ref(py))) {
            return Ok(assigned);
        }
        Ok(self.catalog_factory(py)?.unwrap_or_else(|| py.None()))
    }

    /// The value a caller who leaves the field out gets, as Pydantic's
    /// `FieldInfo.get_default` answers it: a copy of the default (Pydantic's
    /// `smart_deepcopy`), or the factory's value when `call_default_factory`
    /// asks for it and `PydanticUndefined` when it does not.
    #[pyo3(name = "get_default", signature = (*, call_default_factory=false, validated_data=None))]
    fn resolve_default(
        &self,
        py: Python<'_>,
        call_default_factory: bool,
        validated_data: Option<Bound<'_, PyAny>>,
    ) -> PyResult<Py<PyAny>> {
        if self.default_factory(py)?.is_none(py) {
            let default = self.default_value(py)?;
            return Ok(py
                .import("pydantic._internal._utils")?
                .getattr("smart_deepcopy")?
                .call1((default,))?
                .unbind());
        }
        if !call_default_factory {
            return Ok(py
                .import("pydantic_core")?
                .getattr("PydanticUndefined")?
                .unbind());
        }
        let factory = self.default_factory(py)?;
        let factory = factory.bind(py);
        if takes_data(py, factory)? {
            let Some(data) = validated_data.filter(|d| !d.is_none()) else {
                return Err(pyo3::exceptions::PyValueError::new_err(
                    "The default factory requires the 'validated_data' argument, which was not provided \
                     when calling 'get_default()'.",
                ));
            };
            return Ok(factory.call1((data,))?.unbind());
        }
        Ok(factory.call0()?.unbind())
    }

    /// `copy.copy(info)`: a field of its own with what this one states now
    /// (a default a caller assigned included), as Pydantic copies a parent's
    /// `FieldInfo` into a subclass when the subclass is made; a default
    /// assigned to one afterwards is not the other's.
    fn __copy__(&self, py: Python<'_>) -> Self {
        let once = |cell: &OnceLock<Py<PyAny>>| {
            let out = OnceLock::new();
            if let Some(value) = cell.get() {
                let _ = out.set(value.clone_ref(py));
            }
            out
        };
        let assigned = self.assigned(|a| Assigned {
            default: a.default.as_ref().map(|d| d.clone_ref(py)),
            factory: a.factory.as_ref().map(|f| f.clone_ref(py)),
        });
        Self {
            annotation: self.annotation.clone(),
            module: self.module.clone(),
            required: self.required,
            description: self.description.clone(),
            default: self.default.clone(),
            factory: self.factory.clone(),
            metadata: self.metadata.clone(),
            resolved: once(&self.resolved),
            rebuilt: once(&self.rebuilt),
            fallback: once(&self.fallback),
            made_by: once(&self.made_by),
            assigned: protocore::exec::lock::LevelLock::new(
                protocore::exec::lock::Level::Cell,
                assigned,
            ),
        }
    }

    fn is_required(&self, py: Python<'_>) -> PyResult<bool> {
        if self.assigned(|a| a.default.is_none() && a.factory.is_none()) {
            return Ok(self.required);
        }
        self.stated_required(py)
    }

    fn __repr__(&self) -> String {
        format!(
            "FieldInfo(annotation={}, required={})",
            self.annotation,
            if self.required { "True" } else { "False" }
        )
    }
}

// ---- a field's declared type, and what it makes of a dumped value --------

/// The fields `model` declares with `Field(exclude=True)`: never in a dump.
pub(crate) fn excluded_fields(name: &str) -> Vec<&'static str> {
    match model(name) {
        Some(spec) => spec
            .fields
            .iter()
            .filter(|f| f.exclude)
            .map(|f| f.name)
            .collect(),
        None => Vec::new(),
    }
}

/// What one field declares, and the module its annotation is written in.
///
/// Every model of the pin is in the catalog, `LoopConstants` included, so
/// the annotation is the text the declaring module wrote.
pub(crate) fn declared(name: &str) -> Vec<(&'static str, &'static str, &'static str)> {
    match model(name) {
        Some(spec) => spec
            .fields
            .iter()
            .map(|field| (field.name, field.annotation, spec.module))
            .collect(),
        None => Vec::new(),
    }
}

/// The model a value being dumped belongs to, read off the Rust type holding it.
///
/// A type says both what it is called and where it was declared, and the
/// catalog says the same two things about every model, so the two are matched
/// on both: the type's path in this crate or in `protocore` is the declaring
/// module's path (`protocore::contracts::types::Message` for
/// `protocore.contracts.types.Message`). A name that matches on its own is not
/// enough: two contracts may each declare a model of one name, and reading one
/// field's declaration off the other contract's model would hand back a member
/// of the wrong enumeration.
pub(crate) fn model_for<T: ?Sized>() -> Option<&'static str> {
    let path = std::any::type_name::<T>();
    let (module, name) = path.rsplit_once("::")?;
    let module = module.replace("::", ".");
    MODELS
        .iter()
        .find(|spec| spec.name == name && spec.module == module)
        .map(|spec| spec.name)
}

/// Read a dump back as the values the fields declare.
///
/// A dump in the reference's python mode hands back what each field holds
/// rather than what it serialises to: a stamp is a `datetime`, a member of an
/// enumeration is that member, and a sequence is the container the declaration
/// names. Only the JSON mode flattens those, and it is a wire contract that it
/// keeps doing so.
pub(crate) fn as_declared(py: Python<'_>, dumped: Py<PyAny>, model: &str) -> PyResult<Py<PyAny>> {
    let fields = declared(model);
    if fields.is_empty() {
        return Ok(dumped);
    }
    let bound = dumped.bind(py);
    let Ok(mapping) = bound.cast::<PyDict>() else {
        return Ok(dumped);
    };
    for (name, annotation, module) in fields {
        let Some(value) = mapping.get_item(name)? else {
            continue;
        };
        if let Some(read) = as_annotated(py, &value, annotation, module)? {
            mapping.set_item(name, read)?;
        }
    }
    for (owner, field) in FROZEN_SEQUENCES {
        if *owner == model
            && let Some(value) = mapping.get_item(field)?
            && let Ok(items) = value.cast::<PyList>()
        {
            mapping.set_item(field, items.to_tuple())?;
        }
    }
    for (owner, field, enumeration) in COMPUTED_MEMBERS {
        if *owner == model
            && let Some(value) = mapping.get_item(field)?
            && value.is_instance_of::<PyString>()
        {
            let module = model_spec_module(model).unwrap_or_default();
            mapping.set_item(
                field,
                self::enumeration(py, enumeration, module)?.call1((value,))?,
            )?;
        }
    }
    Ok(dumped)
}

/// The fields a validator of the reference turns into a tuple whatever
/// sequence it is given (`Message.content_blocks`).
pub(crate) const FROZEN_SEQUENCES: &[(&str, &str)] = &[("Message", "content_blocks")];

/// Computed fields whose value is a member of an enumeration: a python-mode
/// dump holds the member.
const COMPUTED_MEMBERS: &[(&str, &str, &str)] = &[("Message", "origin", "MessageOrigin")];

fn model_spec_module(model: &str) -> Option<&'static str> {
    MODELS
        .iter()
        .find(|spec| spec.name == model)
        .map(|spec| spec.module)
}

thread_local! {
    static READING_FIELDS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// Run `read` as a read of an instance's fields: a nested model the extension
/// builds reads back as an instance of it (a dump keeps the dictionary).
pub(crate) fn reading_fields<T>(read: impl FnOnce() -> PyResult<T>) -> PyResult<T> {
    READING_FIELDS.with(|depth| depth.set(depth.get() + 1));
    let out = read();
    READING_FIELDS.with(|depth| depth.set(depth.get() - 1));
    out
}

fn in_field_read() -> bool {
    READING_FIELDS.with(|depth| depth.get() > 0)
}

/// One field of a dump read back as the type that field declares.
pub(crate) fn as_declared_field(
    py: Python<'_>,
    value: Py<PyAny>,
    model: &str,
    field: &str,
) -> PyResult<Py<PyAny>> {
    let Some((_, annotation, module)) = declared(model)
        .into_iter()
        .find(|(name, _, _)| *name == field)
    else {
        return Ok(value);
    };
    match as_annotated(py, value.bind(py), annotation, module)? {
        Some(read) => Ok(read),
        None => Ok(value),
    }
}

/// One dumped value as `annotation` (written in `module`) declares it, for a
/// caller that already holds the field's declaration.
pub(crate) fn as_declared_value(
    py: Python<'_>,
    value: Py<PyAny>,
    annotation: &str,
    module: &str,
) -> PyResult<Py<PyAny>> {
    // A scalar annotation holds what JSON reads back; nothing to look up.
    if matches!(
        annotation,
        "int"
            | "float"
            | "bool"
            | "str"
            | "int | None"
            | "float | None"
            | "bool | None"
            | "str | None"
    ) {
        return Ok(value);
    }
    match as_annotated(py, value.bind(py), annotation, module)? {
        Some(read) => Ok(read),
        None => Ok(value),
    }
}

/// One dumped value as its annotation declares it, or nothing where the dump
/// already holds what the declaration asks for (the function the tests ask
/// through `_rs._read_annotated`).
pub(crate) fn read_annotated(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    annotation: &str,
) -> PyResult<Option<Py<PyAny>>> {
    as_annotated(py, value, annotation, "protocore.contracts.types")
}

/// One dumped value as its annotation declares it, or nothing where the dump
/// already holds what the declaration asks for.
fn as_annotated(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    annotation: &str,
    module: &str,
) -> PyResult<Option<Py<PyAny>>> {
    let text = annotation.trim();
    // What JSON reads back is already what these declare (a payload's
    // `dict[str, Any]` asks this of every value).
    if matches!(
        text,
        "Any" | "object" | "str" | "int" | "float" | "bool" | "None"
    ) {
        return Ok(None);
    }
    if let Some(("Annotated", args)) = subscript(text)
        && let Some(first) = args.first()
    {
        return as_annotated(py, value, first, module);
    }
    let arms = split_top(text, '|');
    if arms.len() > 1 {
        // Nothing is the one value every arm of an optional accepts as it is;
        // otherwise the first arm that has something to say about the value
        // wins, which is the arm whose type it actually holds.
        if value.is_none() {
            return Ok(None);
        }
        for arm in arms {
            if arm.trim() == "None" {
                continue;
            }
            if let Some(read) = as_annotated(py, value, arm, module)? {
                return Ok(Some(read));
            }
        }
        return Ok(None);
    }
    if let Some((head, args)) = subscript(text) {
        return match head {
            "list" | "Sequence" | "MutableSequence" | "Iterable" => {
                as_sequence(py, value, &args, module, Container::List)
            }
            "tuple" => as_sequence(py, value, &args, module, Container::Tuple),
            "set" | "MutableSet" | "AbstractSet" => {
                as_sequence(py, value, &args, module, Container::Set)
            }
            "frozenset" => as_sequence(py, value, &args, module, Container::Frozen),
            "dict" | "Mapping" | "MutableMapping" => as_mapping(py, value, &args, module),
            // A literal pinned to one member of an enumeration is still that
            // enumeration's member, and reads back as one.
            "Literal" => match args.first().and_then(|first| first.split_once('.')) {
                Some((owner, _)) => as_annotated(py, value, owner, module),
                None => literal_choice(py, value, text, module),
            },
            _ => Ok(None),
        };
    }
    if text == "bytes" {
        if !value.is_instance_of::<PyString>() {
            return Ok(None);
        }
        // A body a model's own wire form prefixes (`WorkspaceUnit.content` is
        // `base64:` + the standard encoding; the prefix has a character the
        // alphabet has not, so it names no plain body).
        let text: String = value.extract()?;
        let plain = text.strip_prefix("base64:").unwrap_or(&text);
        return Ok(Some(
            py.import("base64")?
                .call_method1("b64decode", (plain,))?
                .unbind(),
        ));
    }
    if text == "datetime" {
        let Ok(iso) = value.extract::<String>() else {
            return Ok(None);
        };
        // Text no reader of the pin reads (an offset of a whole day, which
        // only a `datetime` object the instance holds itself can have) stays
        // text here; the dump writes that object over it.
        return match protocore::contracts::types::Timestamp::parse_str(&iso) {
            Ok(stamp) => Ok(Some(crate::types::model_datetime::stamp_to_py(
                py, &stamp, false,
            )?)),
            Err(_) => Ok(None),
        };
    }
    if let Some(spec) = model_spec(py, text) {
        if value.cast::<PyDict>().is_err() {
            return Ok(None);
        }
        // A model the extension builds reads back as an instance of it, as
        // the reference's field holds one; any other as its declared dump.
        if in_field_read()
            && let Some(class) = native_model_class(py, spec.module, text)?
        {
            return Ok(Some(
                class.call_method1("model_validate", (value,))?.unbind(),
            ));
        }
        return Ok(Some(as_declared(py, value.clone().unbind(), text)?));
    }
    // A union alias of models in a python-mode dump: the member the value's
    // `kind` pins reads its fields as it declares them (a block's `kind` is
    // the enumeration's member, as the reference's dump holds it).
    if !in_field_read()
        && let Ok(entries) = value.cast::<PyDict>()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && let Some(wanted) = entries
            .get_item("kind")?
            .and_then(|k| k.extract::<String>().ok())
        && let Ok(alias) = facade_name(py, module, text)
        && !alias.is_instance_of::<PyType>()
        && let Ok(members) = alias.getattr("__args__")
    {
        for member in members.try_iter()? {
            let member = member?;
            let Ok(class) = member.cast::<PyType>() else {
                continue;
            };
            let name = class.name()?.extract::<String>()?;
            let owner = class.module()?.extract::<String>()?;
            if literal_kind(py, &owner, &name)?.as_deref() == Some(wanted.as_str()) {
                return Ok(Some(as_declared(py, value.clone().unbind(), &name)?));
            }
        }
        return Ok(None);
    }
    // A union alias of models (`ContentBlock`): the first of its members
    // the extension builds that accepts the value.
    if in_field_read()
        && value.cast::<PyDict>().is_ok()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && let Ok(alias) = facade_name(py, module, text)
        && let Ok(members) = alias.getattr("__args__")
        && !alias.is_instance_of::<PyType>()
    {
        // A member pinned to the value's `kind` by a literal is the one: the
        // reference's union picks it without trying the others.
        let wanted = value
            .cast::<PyDict>()
            .ok()
            .and_then(|d| d.get_item("kind").ok().flatten())
            .and_then(|k| k.extract::<String>().ok());
        if let Some(wanted) = wanted {
            for member in members.try_iter()? {
                let member = member?;
                let Ok(class) = member.cast::<PyType>() else {
                    continue;
                };
                let Ok(name) = class.name().and_then(|n| n.extract::<String>()) else {
                    continue;
                };
                let Ok(owner) = class.module().and_then(|m| m.extract::<String>()) else {
                    continue;
                };
                if literal_kind(py, &owner, &name)?.as_deref() == Some(wanted.as_str())
                    && native_model_class(py, &owner, &name)?.is_some()
                {
                    return Ok(Some(
                        class.call_method1("model_validate", (value,))?.unbind(),
                    ));
                }
            }
        }
        for member in members.try_iter()? {
            let member = member?;
            let Ok(class) = member.cast::<PyType>() else {
                continue;
            };
            let Ok(name) = class.name().and_then(|n| n.extract::<String>()) else {
                continue;
            };
            let Ok(owner) = class.module().and_then(|m| m.extract::<String>()) else {
                continue;
            };
            if native_model_class(py, &owner, &name)?.is_none() {
                continue;
            }
            if let Ok(read) = class.call_method1("model_validate", (value,)) {
                return Ok(Some(read.unbind()));
            }
        }
    }
    // A name the module binds to a `Literal` (`HookActionLiteral`).
    if value.is_instance_of::<PyString>()
        && text.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        && let Some(choice) = literal_choice(py, value, text, module)?
    {
        return Ok(Some(choice));
    }
    if is_enum(py, text) {
        let Ok(member) = value.cast::<PyString>() else {
            return Ok(None);
        };
        return Ok(Some(enum_member(py, text, module, member)?.unbind()));
    }
    Ok(None)
}

/// The annotation `text` of `module` as the type itself, evaluated once per
/// pair for the process: `FieldInfo.annotation` hands out this object, and
/// a field of a `Literal` reads back as one of its arguments
/// ([`literal_choice`]), so the two are the same objects.
pub(crate) fn resolved_annotation(py: Python<'_>, module: &str, text: &str) -> PyResult<Py<PyAny>> {
    static KNOWN: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();
    let known = KNOWN.get_or_init(py, || PyDict::new(py).unbind()).bind(py);
    if let Some(found) = known.get_item((module, text))? {
        return Ok(found.unbind());
    }
    let ns = namespace(py, module)?;
    let value = evaluate(py, &ns, text)?;
    // Two threads evaluating at once keep the first object.
    if let Some(found) = known.get_item((module, text))? {
        return Ok(found.unbind());
    }
    known.set_item((module, text), &value)?;
    Ok(value)
}

/// The arguments of the `Literal` the annotation `text` of `module` is
/// (written out, or a name the module binds to one); `None` for any other
/// annotation. Found once per pair.
fn literal_arguments(py: Python<'_>, text: &str, module: &str) -> PyResult<Option<Py<PyTuple>>> {
    static KNOWN: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();
    let known = KNOWN.get_or_init(py, || PyDict::new(py).unbind()).bind(py);
    if let Some(found) = known.get_item((module, text))? {
        return Ok(found.cast_into::<PyTuple>().ok().map(Bound::unbind));
    }
    let resolved = if text.starts_with("Literal[") {
        resolved_annotation(py, module, text).map(|value| value.into_bound(py))
    } else {
        facade_name(py, module, text)
    };
    // A name the module does not bind yet (still importing) is asked again;
    // one a module that finished importing does not bind is no literal.
    let Ok(resolved) = resolved else {
        if !module_initializing(py, module) {
            known.set_item((module, text), py.None())?;
        }
        return Ok(None);
    };
    let typing = py.import("typing")?;
    let origin = typing.call_method1("get_origin", (&resolved,))?;
    let found = match origin.is(&typing.getattr("Literal")?) {
        true => Some(
            typing
                .call_method1("get_args", (&resolved,))?
                .cast_into::<PyTuple>()?,
        ),
        false => None,
    };
    match &found {
        Some(args) => known.set_item((module, text), args)?,
        None => known.set_item((module, text), py.None())?,
    }
    Ok(found.map(Bound::unbind))
}

/// Whether `module` is not imported yet or still importing.
fn module_initializing(py: Python<'_>, module: &str) -> bool {
    let Ok(modules) = py.import("sys").and_then(|sys| sys.getattr("modules")) else {
        return true;
    };
    let Ok(found) = modules.get_item(module) else {
        return true;
    };
    found
        .getattr("__spec__")
        .and_then(|spec| spec.getattr("_initializing"))
        .and_then(|flag| flag.is_truthy())
        .unwrap_or(false)
}

/// The argument of the `Literal` annotation `text` that text `value` equals,
/// itself: Pydantic hands back the literal's own object, so the value of a
/// field is the constant it was declared with (`result.action is
/// HookActionKind.DENY`), not a new string equal to it.
fn literal_choice(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    text: &str,
    module: &str,
) -> PyResult<Option<Py<PyAny>>> {
    let Ok(given) = value.cast::<PyString>() else {
        return Ok(None);
    };
    let Some(args) = literal_arguments(py, text, module)? else {
        return Ok(None);
    };
    let given = given.to_str()?;
    for arg in args.bind(py).iter() {
        if let Ok(choice) = arg.cast_exact::<PyString>()
            && choice.to_str()? == given
        {
            return Ok(Some(arg.unbind()));
        }
    }
    Ok(None)
}

/// `facade_attr(module, name)`, looked up once per pair (an annotation's
/// name, which the facade binds once).
fn facade_name<'py>(py: Python<'py>, module: &str, name: &str) -> PyResult<Bound<'py, PyAny>> {
    static KNOWN: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();
    let known = KNOWN.get_or_init(py, || PyDict::new(py).unbind()).bind(py);
    // Only what the module binds is kept: a name it does not bind yet (a
    // module still importing) is asked again.
    if let Some(found) = known.get_item((module, name))? {
        return Ok(found);
    }
    let found = crate::bind::leaves::facade_attr(py, module, name)?;
    known.set_item((module, name), &found)?;
    Ok(found)
}

/// The value a model's `kind` field is pinned to by a literal of an
/// enumeration member (`Literal[ContentBlockKind.text]`), if it is.
fn literal_kind(py: Python<'_>, module: &str, model: &str) -> PyResult<Option<String>> {
    static KNOWN: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();
    let known = KNOWN.get_or_init(py, || PyDict::new(py).unbind()).bind(py);
    if let Some(found) = known.get_item((module, model))? {
        return found.extract();
    }
    let found = literal_kind_uncached(py, module, model)?;
    known.set_item((module, model), found.as_deref())?;
    Ok(found)
}

fn literal_kind_uncached(py: Python<'_>, module: &str, model: &str) -> PyResult<Option<String>> {
    let Some(spec) = MODELS
        .iter()
        .find(|s| s.name == model && s.module == module)
    else {
        return Ok(None);
    };
    let Some(field) = spec.fields.iter().find(|f| f.name == "kind") else {
        return Ok(None);
    };
    let Some(("Literal", args)) = subscript(field.annotation.trim()) else {
        return Ok(None);
    };
    let Some((owner, member)) = args.first().and_then(|a| a.trim().split_once('.')) else {
        return Ok(None);
    };
    Ok(enumeration(py, owner, module)?
        .getattr(member)?
        .getattr("value")?
        .extract::<String>()
        .ok())
}

/// The facade's class `module.name` when the extension builds it (a stand-in
/// is not a class).
fn native_model_class<'py>(
    py: Python<'py>,
    module: &str,
    name: &str,
) -> PyResult<Option<Bound<'py, PyType>>> {
    static KNOWN: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();
    let known = KNOWN.get_or_init(py, || PyDict::new(py).unbind()).bind(py);
    if let Some(found) = known.get_item((module, name))? {
        return Ok(found.cast_into::<PyType>().ok());
    }
    let found = native_model_class_uncached(py, module, name)?;
    // A class found is kept; a name not found yet is asked again.
    if let Some(class) = &found {
        known.set_item((module, name), class)?;
    }
    Ok(found)
}

fn native_model_class_uncached<'py>(
    py: Python<'py>,
    module: &str,
    name: &str,
) -> PyResult<Option<Bound<'py, PyType>>> {
    let Ok(found) = crate::bind::leaves::facade_attr(py, module, name) else {
        return Ok(None);
    };
    match found.cast_into::<PyType>() {
        Ok(class) if class.hasattr("model_validate")? => Ok(Some(class)),
        _ => Ok(None),
    }
}

/// The container a sequence annotation names.
enum Container {
    List,
    Tuple,
    Set,
    Frozen,
}

fn as_sequence(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    args: &[&str],
    module: &str,
    container: Container,
) -> PyResult<Option<Py<PyAny>>> {
    let Ok(items) = value.cast::<PyList>() else {
        return Ok(None);
    };
    // `tuple[X, ...]` holds any number of one type; `tuple[A, B]` holds one of
    // each, in the order it names them.
    let repeated = args.len() != 2 || args.get(1).map(|a| a.trim()) == Some("...");
    let mut read: Vec<Py<PyAny>> = Vec::with_capacity(items.len());
    let mut changed = false;
    for (index, item) in items.iter().enumerate() {
        let annotation = match repeated {
            true => args.first().copied(),
            false => args.get(index).copied(),
        };
        match annotation.and_then(|a| as_annotated(py, &item, a, module).transpose()) {
            Some(read_item) => {
                read.push(read_item?);
                changed = true;
            }
            None => read.push(item.unbind()),
        }
    }
    Ok(match container {
        Container::List if !changed => None,
        Container::List => Some(PyList::new(py, read)?.into_any().unbind()),
        Container::Tuple => Some(PyTuple::new(py, read)?.into_any().unbind()),
        Container::Set => Some(PySet::new(py, read)?.into_any().unbind()),
        Container::Frozen => Some(PyFrozenSet::new(py, read)?.into_any().unbind()),
    })
}

fn as_mapping(
    py: Python<'_>,
    value: &Bound<'_, PyAny>,
    args: &[&str],
    module: &str,
) -> PyResult<Option<Py<PyAny>>> {
    let Ok(entries) = value.cast::<PyDict>() else {
        return Ok(None);
    };
    let Some(annotation) = args.get(1) else {
        return Ok(None);
    };
    let mut changed = false;
    let out = PyDict::new(py);
    for (key, item) in entries.iter() {
        match as_annotated(py, &item, annotation, module)? {
            Some(read) => {
                out.set_item(&key, read)?;
                changed = true;
            }
            None => out.set_item(&key, &item)?,
        }
    }
    Ok(match changed {
        true => Some(out.into_any().unbind()),
        false => None,
    })
}

/// The model of the catalog named `name` (the first, as a scan finds it).
fn model_spec(py: Python<'_>, name: &str) -> Option<&'static ModelSpec> {
    static BY_NAME: pyo3::sync::PyOnceLock<std::collections::HashMap<&'static str, usize>> =
        pyo3::sync::PyOnceLock::new();
    let index = BY_NAME.get_or_init(py, || {
        let mut index = std::collections::HashMap::new();
        for (i, spec) in MODELS.iter().enumerate() {
            index.entry(spec.name).or_insert(i);
        }
        index
    });
    index.get(name).map(|i| &MODELS[*i])
}

/// Whether `annotation` names a model: a name that starts a capital and is
/// neither a typing construct nor an enumeration (`list[ToolResultImage]`,
/// `ContentBlock | None`), the alias of a union of models included.
pub(crate) fn holds_model_annotation(py: Python<'_>, annotation: &str) -> bool {
    const TYPING: &[&str] = &[
        "Any",
        "Literal",
        "Annotated",
        "Optional",
        "Union",
        "Sequence",
        "Mapping",
        "MutableSequence",
        "MutableMapping",
        "MutableSet",
        "AbstractSet",
        "Iterable",
        "None",
    ];
    annotation
        .split(|c: char| !(c.is_ascii_alphanumeric() || c == '_'))
        .any(|word| {
            word.starts_with(|c: char| c.is_ascii_uppercase())
                && !TYPING.contains(&word)
                && !is_enum(py, word)
        })
}

/// Whether the catalog declares an enumeration named `name`.
fn is_enum(py: Python<'_>, name: &str) -> bool {
    static NAMES: pyo3::sync::PyOnceLock<std::collections::HashSet<&'static str>> =
        pyo3::sync::PyOnceLock::new();
    NAMES
        .get_or_init(py, || ENUMS.iter().map(|spec| spec.name).collect())
        .contains(name)
}

/// `Enum(value)` of the enumeration `name` that `module`'s annotation names,
/// the class looked up once per pair and the member read from its
/// `_value2member_map_` (what `Enum.__call__` reads first).
fn enum_member<'py>(
    py: Python<'py>,
    name: &str,
    module: &str,
    value: &Bound<'py, PyString>,
) -> PyResult<Bound<'py, PyAny>> {
    static CLASSES: pyo3::sync::PyOnceLock<Py<PyDict>> = pyo3::sync::PyOnceLock::new();
    let classes = CLASSES
        .get_or_init(py, || PyDict::new(py).unbind())
        .bind(py);
    let key = (module, name);
    let class = match classes.get_item(key)? {
        Some(class) => class,
        None => {
            let class = enumeration(py, name, module)?;
            classes.set_item(key, &class)?;
            class
        }
    };
    if let Ok(members) = class.getattr(pyo3::intern!(py, "_value2member_map_"))
        && let Ok(members) = members.cast::<PyDict>()
        && let Some(member) = members.get_item(value)?
    {
        return Ok(member);
    }
    class.call1((value,))
}

/// One enumeration by name, out of the module whose annotation named it.
///
/// A name in an annotation means what it meant where it was written, so the
/// declaring module is asked first; a module that merely uses a name another
/// contract declares is answered by looking through the contracts.
fn enumeration<'py>(py: Python<'py>, name: &str, module: &str) -> PyResult<Bound<'py, PyAny>> {
    if let Ok(imported) = py.import(module)
        && let Ok(cls) = imported.getattr(name)
    {
        return Ok(cls);
    }
    for candidate in MODULES.iter() {
        if let Ok(imported) = py.import(*candidate)
            && let Ok(cls) = imported.getattr(name)
        {
            return Ok(cls);
        }
    }
    Err(pyo3::exceptions::PyKeyError::new_err(name.to_string()))
}

/// The head of a subscripted annotation and the arguments it subscripts it
/// with, split where the annotation itself is, not inside a nested subscript.
fn subscript(text: &str) -> Option<(&str, Vec<&str>)> {
    let text = text.trim();
    let open = text.find('[')?;
    if !text.ends_with(']') {
        return None;
    }
    let head = text[..open].trim();
    let inner = &text[open + 1..text.len() - 1];
    Some((head, split_top(inner, ',')))
}

/// Split on a separator at the outermost level of an annotation.
fn split_top(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let mut depth = 0usize;
    let mut start = 0usize;
    for (index, ch) in text.char_indices() {
        match ch {
            '[' | '(' => depth += 1,
            ']' | ')' => depth = depth.saturating_sub(1),
            _ if ch == separator && depth == 0 => {
                parts.push(text[start..index].trim());
                start = index + ch.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts.retain(|part| !part.is_empty());
    parts
}

// ---- printing one, and putting one away ---------------------------------

/// A model written out the way the reference writes one.
///
/// Every declared field, in the order it was declared, as the value the field
/// now holds. A log line carrying a model carries its content on the reference,
/// and a line reading `<... object at 0x…>` instead has lost the thing it was
/// written to record.
pub(crate) fn model_repr(
    slf: &Bound<'_, PyAny>,
    name: &str,
    joiner: &str,
    titled: bool,
) -> PyResult<String> {
    let mut parts: Vec<String> = Vec::new();
    for (field, _annotation, _module) in declared(name) {
        let Ok(value) = slf.getattr(field) else {
            continue;
        };
        parts.push(format!("{field}={}", value.repr()?.to_str()?));
    }
    // The fields a Python subclass declares come after the parent's, and the
    // computed ones after every field, as Pydantic writes them.
    let py = slf.py();
    let kind = slf.get_type();
    if let Ok(shadow) = kind.getattr(pyo3::intern!(py, "__protocore_fields__")) {
        let held = crate::types::model::instance_dict(slf)?;
        for field in shadow.getattr("model_fields")?.try_iter()? {
            let field = field?;
            let value = held
                .get_item(&field)?
                .unwrap_or_else(|| py.None().into_bound(py));
            parts.push(format!("{}={}", field.str()?, value.repr()?.to_str()?));
        }
    }
    for field in computed_fields(name) {
        let value = slf.getattr(*field)?;
        parts.push(format!("{field}={}", value.repr()?.to_str()?));
    }
    let body = parts.join(joiner);
    Ok(match titled {
        true => format!("{}({body})", kind.name()?),
        false => body,
    })
}

/// The computed fields a model of the pin declares (`@computed_field`), in
/// order. Only `Message` declares one; the parity probe asks the pin's
/// `model_computed_fields` of every model and holds this table to it.
const COMPUTED_FIELDS: [(&str, &[&str]); 1] = [("Message", &["origin"])];

/// The computed fields of `model`.
pub(crate) fn computed_fields(model: &str) -> &'static [&'static str] {
    COMPUTED_FIELDS
        .iter()
        .find(|(owner, _)| *owner == model)
        .map(|(_, names)| *names)
        .unwrap_or(&[])
}

/// How a model is put away and read back.
///
/// A model of the base (`frozen_py_model!`) travels by its state, as a
/// Pydantic model does: the instance dictionary (the field objects
/// themselves, nested models of their own classes included) and the record of
/// which fields a caller supplied, so what is read back is equal to what was
/// put away and says the same about what was set. A model outside the base
/// travels as its dump and is read back by validating it.
pub(crate) fn model_reduce(slf: &Bound<'_, PyAny>) -> PyResult<Py<PyAny>> {
    let py = slf.py();
    if let Ok(reduce) = slf.getattr(pyo3::intern!(py, "_protocore_reduce")) {
        return Ok(reduce.call0()?.unbind());
    }
    let payload = crate::types::pydantic::while_reading_back(|| slf.call_method0("model_dump"))?;
    // Read back by validating, the dump must name what the caller supplied
    // and no more: a field the dump adds is one `model_fields_set` of what
    // is read back would call supplied (`ConstantGroup`).
    if let Ok(dict) = payload.cast::<PyDict>()
        && let Ok(set) = slf.getattr(pyo3::intern!(py, "model_fields_set"))
    {
        let unset: Vec<Bound<'_, PyAny>> = dict
            .keys()
            .iter()
            .filter(|name| !set.contains(name).unwrap_or(true))
            .collect();
        for name in unset {
            dict.del_item(name)?;
        }
    }
    let builder = slf.get_type().getattr("model_validate")?;
    Ok((builder, (payload,)).into_pyobject(py)?.into_any().unbind())
}

/// Publish the declared fields on a model class.
///
/// A model class answers this without an instance, so it is a second block of
/// methods on the same type rather than a wrapper around one.
#[macro_export]
macro_rules! model_class_fields {
    ($pystruct:ident, $pyname:literal) => {
        #[pyo3::pymethods]
        impl $pystruct {
            /// What this model declares: every field, and what each one is.
            #[classattr]
            fn model_fields(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::types::PyDict>> {
                $crate::types::model_meta::declared_fields(py, $pyname)
            }

            /// The class's configuration, as the reference states it.
            #[classattr]
            fn model_config(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::types::PyDict>> {
                $crate::types::model_meta::declared_config(py, $pyname)
            }
        }
    };
}

/// Publish the JSON schema on a model class.
#[macro_export]
macro_rules! model_class_schema {
    ($pystruct:ident, $pyname:literal) => {
        #[pyo3::pymethods]
        impl $pystruct {
            /// The JSON schema of a document of this model.
            #[classmethod]
            #[pyo3(signature = (*args, **kwargs))]
            fn model_json_schema(
                cls: &pyo3::Bound<'_, pyo3::types::PyType>,
                args: &pyo3::Bound<'_, pyo3::types::PyTuple>,
                kwargs: Option<&pyo3::Bound<'_, pyo3::types::PyDict>>,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                let request = $crate::types::model_meta::SchemaRequest::read(args, kwargs)?;
                let schema = $crate::types::model_meta::json_schema_for(cls.py(), $pyname, &request)?;
                $crate::types::model_api::rebuilt_schema(cls, schema)
            }

            /// Pydantic's `model_rebuild`: `None` for a class that is
            /// complete, as every native class is; with `force=True` the
            /// defaults its `model_fields` state now become the class's
            /// (`model_api`), and the answer is `True`.
            #[classmethod]
            #[pyo3(signature = (*, force=false, raise_errors=true, _parent_namespace_depth=2, _types_namespace=None))]
            fn model_rebuild(
                cls: &pyo3::Bound<'_, pyo3::types::PyType>,
                force: bool,
                raise_errors: bool,
                _parent_namespace_depth: i64,
                _types_namespace: Option<pyo3::Bound<'_, pyo3::PyAny>>,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                let _ = _parent_namespace_depth;
                $crate::types::model_api::rebuild(cls, $pyname, force, raise_errors, _types_namespace.as_ref())
            }

            /// Pydantic's `model_computed_fields`.
            #[classattr]
            fn model_computed_fields(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::computed_fields_attribute(py)
            }

            /// The `model_post_init` Pydantic gives the pin's class.
            #[classattr]
            #[pyo3(name = "model_post_init")]
            fn pydantic_model_post_init(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::post_init(py, $pyname)
            }

            /// `model_validate_strings` (`model/pydantic_api.py`).
            #[classattr]
            #[pyo3(name = "model_validate_strings")]
            fn pydantic_model_validate_strings(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::validate_strings_method(py)
            }

            /// The version 1 `copy` (`model/pydantic_api.py`).
            #[classattr]
            #[pyo3(name = "copy")]
            fn pydantic_copy(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::written(py, "copy")
            }

            /// Pydantic's own `model_parametrized_name`.
            #[classattr]
            #[pyo3(name = "model_parametrized_name")]
            fn pydantic_model_parametrized_name(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "model_parametrized_name")
            }

            /// Pydantic's own version 1 `dict`.
            #[classattr]
            #[pyo3(name = "dict")]
            fn pydantic_dict(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "dict")
            }

            /// Pydantic's own version 1 `json`.
            #[classattr]
            #[pyo3(name = "json")]
            fn pydantic_json(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "json")
            }

            /// Pydantic's own version 1 `parse_obj`.
            #[classattr]
            #[pyo3(name = "parse_obj")]
            fn pydantic_parse_obj(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "parse_obj")
            }

            /// Pydantic's own version 1 `parse_raw`.
            #[classattr]
            #[pyo3(name = "parse_raw")]
            fn pydantic_parse_raw(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "parse_raw")
            }

            /// Pydantic's own version 1 `parse_file`.
            #[classattr]
            #[pyo3(name = "parse_file")]
            fn pydantic_parse_file(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "parse_file")
            }

            /// Pydantic's own version 1 `from_orm`.
            #[classattr]
            #[pyo3(name = "from_orm")]
            fn pydantic_from_orm(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "from_orm")
            }

            /// Pydantic's own version 1 `construct`.
            #[classattr]
            #[pyo3(name = "construct")]
            fn pydantic_construct(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "construct")
            }

            /// Pydantic's own version 1 `schema`.
            #[classattr]
            #[pyo3(name = "schema")]
            fn pydantic_schema(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "schema")
            }

            /// Pydantic's own version 1 `schema_json`.
            #[classattr]
            #[pyo3(name = "schema_json")]
            fn pydantic_schema_json(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "schema_json")
            }

            /// Pydantic's own version 1 `validate`.
            #[classattr]
            #[pyo3(name = "validate")]
            fn pydantic_validate(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "validate")
            }

            /// Pydantic's own version 1 `update_forward_refs`.
            #[classattr]
            #[pyo3(name = "update_forward_refs")]
            fn pydantic_update_forward_refs(py: pyo3::Python<'_>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_api::borrowed(py, "update_forward_refs")
            }

            /// The same schema with every reference written out, for a host
            /// that embeds it in a document of its own.
            #[classmethod]
            #[pyo3(name = "_inline_json_schema")]
            fn inline_json_schema(
                cls: &pyo3::Bound<'_, pyo3::types::PyType>,
            ) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_meta::inlined_json_schema(cls.py(), $pyname)
            }
        }
    };
}

/// Publish the three things a caller does with a model that are not reading a
/// field off it: print it, log it, and put it away.
#[macro_export]
macro_rules! model_class_text {
    ($pystruct:ident, $pyname:literal) => {
        #[pyo3::pymethods]
        impl $pystruct {
            /// Every field and what it holds, the way the reference writes a
            /// model out — so a log line carrying one carries its content.
            fn __repr__(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<String> {
                $crate::types::model_meta::model_repr(slf.as_any(), $pyname, ", ", true)
            }

            /// The same content without the class name in front of it, which
            /// is what the reference reads as text rather than as a record.
            fn __str__(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<String> {
                $crate::types::model_meta::model_repr(slf.as_any(), $pyname, " ", false)
            }

            /// Put one away as what a caller supplied, and read it back by
            /// validating that — so a model survives a queue or a cache.
            fn __reduce__(slf: &pyo3::Bound<'_, Self>) -> pyo3::PyResult<pyo3::Py<pyo3::PyAny>> {
                $crate::types::model_meta::model_reduce(slf.as_any())
            }
        }
    };
}

/// Publish both, which is what a model class carries unless it states its own
/// schema for a reason.
#[macro_export]
macro_rules! model_class_meta {
    ($pystruct:ident, $pyname:literal) => {
        $crate::model_class_fields!($pystruct, $pyname);
        $crate::model_class_schema!($pystruct, $pyname);
        $crate::model_class_text!($pystruct, $pyname);
    };
}

/// The fields of `model` declared `Literal[...]` whose default is text that
/// is not a name: the ones that read back as the default's own object when
/// the caller did not give them (`text_default_read`).
pub(crate) fn text_default_fields(py: Python<'_>, model: &str) -> &'static [&'static str] {
    static ALL: pyo3::sync::PyOnceLock<std::collections::HashMap<&'static str, Vec<&'static str>>> =
        pyo3::sync::PyOnceLock::new();
    ALL.get_or_init(py, || {
        let mut all: std::collections::HashMap<&'static str, Vec<&'static str>> =
            std::collections::HashMap::new();
        for spec in MODELS.iter() {
            for field in spec.fields {
                let Some(default) = field.default else {
                    continue;
                };
                let quoted = default
                    .strip_prefix('\'')
                    .and_then(|d| d.strip_suffix('\''))
                    .or_else(|| default.strip_prefix('"').and_then(|d| d.strip_suffix('"')));
                if field.annotation.starts_with("Literal[")
                    && quoted
                        .is_some_and(|t| !t.chars().all(|c| c.is_ascii_alphanumeric() || c == '_'))
                {
                    all.entry(spec.name).or_default().push(field.name);
                }
            }
        }
        all
    })
    .get(model)
    .map(Vec::as_slice)
    .unwrap_or(&[])
}

/// What a field of `fields` reads back as when the value is the text its
/// default states and the caller did not give it: the default's own object
/// (`info.default`), as the pin's field holds it; anything else is left to
/// the declared reading, which hands back the literal's argument.
pub(crate) fn text_default_read(
    py: Python<'_>,
    model: &str,
    fields: &[&str],
    name: &str,
    raw: &Bound<'_, PyAny>,
    given: &crate::types::pydantic::GivenFields,
) -> Option<PyResult<Py<PyAny>>> {
    if fields.is_empty() || !fields.contains(&name) {
        return None;
    }
    let text = raw.cast::<PyString>().ok()?;
    let declared = declared_fields(py, model).ok()?;
    let info = declared
        .bind(py)
        .get_item(name)
        .ok()??
        .cast_into::<PyFieldInfo>()
        .ok()?;
    let default = info.get().catalog_default(py).ok()??;
    let same = default
        .bind(py)
        .cast_exact::<PyString>()
        .ok()
        .and_then(|d| Some(d.to_str().ok()? == text.to_str().ok()?))?;
    (same && !given.names_field(name)).then(|| Ok(default))
}
