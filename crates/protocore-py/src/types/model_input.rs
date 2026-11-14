// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What a model takes as its input, before serde reads a word of it.
//!
//! Serde reads a struct from a map, and a derived `Deserialize` reads it from
//! a sequence as well, field by field. Pydantic does not: a model is validated
//! from a mapping or an instance of its class, and anything else is a
//! `model_type` error. So the model base refuses, ahead of the document:
//!
//! * at the top, an input that is not a mapping (`model_validate`,
//!   `model_validate_json`): `Input should be a valid dictionary or instance
//!   of <Model>` (`Input should be an object` for JSON text);
//! * under it, a value that is not a mapping or an instance of the declared
//!   class where a field declares a model: the field itself, a model or
//!   `None`, the items of a `list` / `tuple` / `Sequence` of models, the
//!   values of a `dict` of models, and the members of a union of models
//!   (`ContentBlock`), which pydantic reports one `model_type` error per
//!   member for, located by the member's name.
//!
//! The fields are found from the catalog's annotations of the pin, parsed
//! once per model. One `ValidationError` carries every refusal of the input
//! in the order the fields are declared; an error of another kind in the same
//! input (a missing field, a wrong scalar) is reported once these are fixed,
//! as it is for every other error of the base.

use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList, PyMapping, PyTuple, PyType};

use crate::types::model_catalog::MODELS;

/// The members of the union aliases the annotations name, in the order the
/// pin's alias lists them (the order pydantic reports their errors in).
const UNION_ALIASES: &[(&str, &[&str])] = &[(
    "ContentBlock",
    &[
        "TextBlock",
        "ThinkingBlock",
        "ImageRefBlock",
        "ToolUseBlock",
        "ToolResultBlock",
    ],
)];

/// Where a field declares a model, or models, and how they are held.
enum Shape {
    /// One model, or the members of a union of models (error per member).
    Members(Vec<&'static str>),
    /// `X | None`.
    Optional(Box<Shape>),
    /// `list[X]`, `tuple[X, ...]`, `Sequence[X]`.
    Items(Box<Shape>),
    /// `dict[str, X]`.
    Values(Box<Shape>),
}

/// The fields of one model that declare models.
struct Plan {
    fields: Vec<(&'static str, Shape)>,
}

/// Keys that are addresses hash as themselves: the tables below are read on the
/// path of every construction.
#[derive(Default, Clone, Copy)]
pub(crate) struct AddressHasher(u64);

impl std::hash::Hasher for AddressHasher {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 = self.0.rotate_left(8) ^ u64::from(*byte);
        }
    }

    fn write_usize(&mut self, value: usize) {
        // Addresses of literals share their low bits; mix the high ones in.
        self.0 = (value as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15);
    }
}

pub(crate) type ByAddress<V> = HashMap<usize, V, std::hash::BuildHasherDefault<AddressHasher>>;

thread_local! {
    static PLANS: RefCell<ByAddress<Rc<Plan>>> = RefCell::new(ByAddress::default());
    static CLASSES: RefCell<HashMap<&'static str, Py<PyType>>> = RefCell::new(HashMap::new());
}

fn model_name(token: &str) -> Option<&'static str> {
    MODELS
        .iter()
        .find(|spec| spec.name == token)
        .map(|spec| spec.name)
}

/// Cut `text` at the top-level occurrences of `separator`.
fn split_top(text: &str, separator: char) -> Vec<&str> {
    let mut parts = Vec::new();
    let (mut depth, mut start) = (0usize, 0usize);
    for (at, c) in text.char_indices() {
        match c {
            '[' => depth += 1,
            ']' => depth = depth.saturating_sub(1),
            c if c == separator && depth == 0 => {
                parts.push(text[start..at].trim());
                start = at + c.len_utf8();
            }
            _ => {}
        }
    }
    parts.push(text[start..].trim());
    parts
}

/// The argument list of `head[...]`, if `text` is such a form.
fn arguments<'a>(text: &'a str, heads: &[&str]) -> Option<&'a str> {
    let open = text.find('[')?;
    (heads.contains(&&text[..open]) && text.ends_with(']')).then(|| &text[open + 1..text.len() - 1])
}

fn shape_of(annotation: &str) -> Option<Shape> {
    let alternatives = split_top(annotation, '|');
    if alternatives.len() > 1 {
        let (nones, rest): (Vec<_>, Vec<_>) = alternatives.iter().partition(|alt| **alt == "None");
        if !nones.is_empty() && rest.len() == 1 {
            return Some(Shape::Optional(Box::new(shape_of(rest[0])?)));
        }
        let mut members = Vec::new();
        for alt in &alternatives {
            members.push(model_name(alt)?);
        }
        return Some(Shape::Members(members));
    }
    let text = annotation.trim();
    if let Some(inner) = arguments(text, &["list", "Sequence", "tuple"]) {
        let item = split_top(inner, ',');
        let item = match item.as_slice() {
            [one] => one,
            [one, "..."] => one,
            _ => return None,
        };
        return Some(Shape::Items(Box::new(shape_of(item)?)));
    }
    if let Some(inner) = arguments(text, &["dict"]) {
        return match split_top(inner, ',').as_slice() {
            ["str", value] => Some(Shape::Values(Box::new(shape_of(value)?))),
            _ => None,
        };
    }
    if let Some((_, members)) = UNION_ALIASES.iter().find(|(alias, _)| *alias == text) {
        return Some(Shape::Members(members.to_vec()));
    }
    model_name(text).map(|name| Shape::Members(vec![name]))
}

/// What a class remembers of its checks, so the common construction asks no
/// table anything: the plan of the nested models it holds and the float fields
/// it constrains, each made on first use. A class keeps one per thread.
pub(crate) struct ClassChecks {
    plan: std::cell::OnceCell<Rc<Plan>>,
    floats: std::cell::OnceCell<Rc<Vec<crate::types::model_non_finite::FloatField>>>,
}

impl ClassChecks {
    pub(crate) const fn new() -> Self {
        Self {
            plan: std::cell::OnceCell::new(),
            floats: std::cell::OnceCell::new(),
        }
    }

    fn plan(&self, model: &'static str) -> &Rc<Plan> {
        self.plan.get_or_init(|| plan_of(model))
    }

    pub(crate) fn floats(
        &self,
        model: &str,
    ) -> &Rc<Vec<crate::types::model_non_finite::FloatField>> {
        self.floats
            .get_or_init(|| crate::types::model_non_finite::float_fields(model))
    }
}

fn plan_of(model: &'static str) -> Rc<Plan> {
    if let Some(plan) = PLANS.with(|all| all.borrow().get(&(model.as_ptr() as usize)).cloned()) {
        return plan;
    }
    let fields: Vec<(&'static str, Shape)> = MODELS
        .iter()
        .find(|spec| spec.name == model)
        .map(|spec| {
            spec.fields
                .iter()
                .filter_map(|field| Some((field.name, shape_of(field.annotation)?)))
                .collect()
        })
        .unwrap_or_default();
    let plan = Rc::new(Plan { fields });
    PLANS.with(|all| {
        all.borrow_mut()
            .insert(model.as_ptr() as usize, plan.clone())
    });
    plan
}

/// Whether `input` is what a model reads its fields from: a `dict`, or any
/// `collections.abc.Mapping`.
fn is_mapping(input: &Bound<'_, PyAny>) -> bool {
    input.is_instance_of::<PyDict>() || input.cast::<PyMapping>().is_ok()
}

/// One place in the input.
enum Step {
    Name(&'static str),
    Index(usize),
    Key(Py<PyAny>),
}

/// One value that is not what a field declared, with where it sits and the
/// class it was not.
struct Refusal {
    loc: Vec<Py<PyAny>>,
    input: Py<PyAny>,
    class_name: String,
}

/// The error pydantic raises for the refusals: one `model_type` line each.
fn model_type_error(py: Python<'_>, title: &str, refusals: &[Refusal], json: bool) -> PyErr {
    let built = (|| -> PyResult<PyErr> {
        let lines = PyList::empty(py);
        for refusal in refusals {
            let line = PyDict::new(py);
            line.set_item("type", "model_type")?;
            line.set_item(
                "loc",
                PyTuple::new(py, refusal.loc.iter().map(|item| item.bind(py)))?,
            )?;
            line.set_item("input", refusal.input.bind(py))?;
            let ctx = PyDict::new(py);
            ctx.set_item("class_name", refusal.class_name.as_str())?;
            line.set_item("ctx", ctx)?;
            lines.append(line)?;
        }
        let kwargs = PyDict::new(py);
        kwargs.set_item("input_type", if json { "json" } else { "python" })?;
        let raised = py
            .import("pydantic_core")?
            .getattr("ValidationError")?
            .call_method("from_exception_data", (title, lines), Some(&kwargs))?;
        Ok(PyErr::from_value(raised))
    })();
    built.unwrap_or_else(|failed| failed)
}

thread_local! {
    /// The name a refusal raised under [`TitleGuard`] is titled with.
    static CALLED_AS: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

/// While it lives, a refusal that only knows its native model's name is
/// titled with the class that was called, as Pydantic titles it. Held around
/// the reading of one input, never around a nested model's.
pub(crate) struct TitleGuard(Option<String>);

impl TitleGuard {
    pub(crate) fn class(cls: &Bound<'_, PyType>) -> Self {
        let name = cls.name().ok().map(|name| name.to_string());
        Self(CALLED_AS.with(|slot| slot.replace(name)))
    }
}

impl Drop for TitleGuard {
    fn drop(&mut self) {
        CALLED_AS.with(|slot| *slot.borrow_mut() = self.0.take());
    }
}

/// The title of a refusal of `model`: the class called when a
/// [`TitleGuard`] is held, else the native model's name.
pub(crate) fn called_as(model: &str) -> String {
    CALLED_AS.with(|slot| slot.borrow().clone().unwrap_or_else(|| model.to_owned()))
}

/// What an error is titled with: the class called, or the name of the native
/// one where a constructor is not handed its class.
#[derive(Clone, Copy)]
pub(crate) enum Title<'a, 'py> {
    Class(&'a Bound<'py, PyType>),
    Name(&'static str),
}

impl Title<'_, '_> {
    fn text(&self) -> String {
        match self {
            Title::Class(cls) => cls.name().map(|name| name.to_string()).unwrap_or_default(),
            Title::Name(name) => (*name).to_string(),
        }
    }
}

/// Refuse a top-level input that is neither a mapping nor, for the callers
/// that tested for it already, an instance: a list, a tuple, text, a number,
/// `None`, an object of another model.
pub(crate) fn require_mapping(
    py: Python<'_>,
    title: Title<'_, '_>,
    input: &Bound<'_, PyAny>,
    json: bool,
) -> PyResult<()> {
    if is_mapping(input) {
        return Ok(());
    }
    let title = title.text();
    let refusal = Refusal {
        loc: Vec::new(),
        input: input.clone().unbind(),
        class_name: title.clone(),
    };
    Err(model_type_error(py, &title, &[refusal], json))
}

/// The class `name` of the catalog, as the facade holds it.
fn class_of<'py>(py: Python<'py>, name: &'static str) -> Option<Bound<'py, PyType>> {
    if let Some(class) = CLASSES.with(|all| all.borrow().get(name).map(|c| c.clone_ref(py))) {
        return Some(class.into_bound(py));
    }
    let module = MODELS.iter().find(|spec| spec.name == name)?.module;
    let class = crate::bind::leaves::facade_attr(py, module, name)
        .ok()?
        .cast_into::<PyType>()
        .ok()?;
    CLASSES.with(|all| all.borrow_mut().insert(name, class.clone().unbind()));
    Some(class)
}

thread_local! {
    // A handful of (type, union) pairs ever: a scan beats a hash.
    static KNOWN: RefCell<Vec<(usize, usize, bool)>> = const { RefCell::new(Vec::new()) };
}

/// What was already learned of whether `kind` is an instance of one of
/// `members`, by address and without any call into Python.
fn known_instance(kind: usize, members: &[&'static str]) -> Option<bool> {
    let union = members.as_ptr() as usize;
    KNOWN.with(|all| {
        all.borrow()
            .iter()
            .find(|(held, group, _)| (*held, *group) == (kind, union))
            .map(|(_, _, answer)| *answer)
    })
}

/// Whether `value` is an instance of one of the declared classes, asked once
/// per type and union.
fn is_instance_of_any(py: Python<'_>, members: &[&'static str], value: &Bound<'_, PyAny>) -> bool {
    let kind = value.get_type();
    let key = (kind.as_ptr() as usize, members.as_ptr() as usize);
    if let Some(known) = known_instance(key.0, members) {
        return known;
    }
    // Only a model can be an instance of a model.
    let held = crate::types::model::is_model_type(&kind).unwrap_or(false)
        && members.iter().any(|name| match class_of(py, name) {
            Some(class) => kind.is_subclass(&class).unwrap_or(true),
            // The facade holds no class of that name (a model the wheel does
            // not build): only a model class of the name itself is one.
            None => kind.name().is_ok_and(|held| held == *name),
        });
    // The type is kept alive with the entry, so its address is not reused.
    std::mem::forget(kind.clone().unbind());
    KNOWN.with(|all| all.borrow_mut().push((key.0, key.1, held)));
    held
}

fn walk(
    py: Python<'_>,
    shape: &Shape,
    value: &Bound<'_, PyAny>,
    loc: &mut Vec<Step>,
    json: bool,
    out: &mut Vec<Refusal>,
) -> PyResult<()> {
    match shape {
        Shape::Members(members) => {
            if is_mapping(value) || (!json && is_instance_of_any(py, members, value)) {
                return Ok(());
            }
            for member in members {
                let mut at = located(py, loc);
                if members.len() > 1 {
                    at.push(pyo3::types::PyString::new(py, member).into_any().unbind());
                }
                out.push(Refusal {
                    loc: at,
                    input: value.clone().unbind(),
                    class_name: (*member).to_string(),
                });
            }
            Ok(())
        }
        Shape::Optional(inner) => {
            if value.is_none() {
                return Ok(());
            }
            walk(py, inner, value, loc, json, out)
        }
        Shape::Items(inner) => {
            if let Ok(list) = value.cast::<PyList>() {
                for (at, item) in list.iter().enumerate() {
                    loc.push(Step::Index(at));
                    walk(py, inner, &item, loc, json, out)?;
                    loc.pop();
                }
            } else if let Ok(items) = value.cast::<PyTuple>() {
                for (at, item) in items.iter().enumerate() {
                    loc.push(Step::Index(at));
                    walk(py, inner, &item, loc, json, out)?;
                    loc.pop();
                }
            }
            Ok(())
        }
        Shape::Values(inner) => {
            if let Ok(entries) = value.cast::<PyDict>() {
                for (key, item) in entries.iter() {
                    loc.push(Step::Key(key.unbind()));
                    walk(py, inner, &item, loc, json, out)?;
                    loc.pop();
                }
            }
            Ok(())
        }
    }
}

fn located(py: Python<'_>, loc: &[Step]) -> Vec<Py<PyAny>> {
    loc.iter()
        .map(|step| match step {
            Step::Name(name) => pyo3::types::PyString::new(py, name).into_any().unbind(),
            Step::Index(at) => pyo3::types::PyInt::new(py, *at as u64).into_any().unbind(),
            Step::Key(key) => key.clone_ref(py),
        })
        .collect()
}

/// Whether the input is certainly fine, by pointer comparisons alone: every
/// value under a shaped field is an exact `dict`, `list`, `tuple` or `None`
/// where the shape wants one. Nothing is incremented and nothing Python runs,
/// so it is a few nanoseconds for the common input; `false` means "not sure",
/// and the slower, exact check runs instead.
fn quickly_fine(plan: &Plan, entries: &Bound<'_, PyDict>, json: bool) -> bool {
    use pyo3::ffi;
    let dict_type = std::ptr::addr_of_mut!(ffi::PyDict_Type).cast::<ffi::PyTypeObject>();
    let list_type = std::ptr::addr_of_mut!(ffi::PyList_Type).cast::<ffi::PyTypeObject>();
    let tuple_type = std::ptr::addr_of_mut!(ffi::PyTuple_Type).cast::<ffi::PyTypeObject>();
    let str_type = std::ptr::addr_of_mut!(ffi::PyUnicode_Type).cast::<ffi::PyTypeObject>();

    /// Whether the value at `ptr` meets `shape`, read through borrowed
    /// references alone.
    ///
    /// # Safety
    /// `ptr` is a live object (a borrowed reference out of a container that
    /// nothing here mutates), the thread is attached to the interpreter
    /// throughout, and the four type pointers are the interpreter's own.
    unsafe fn fine(
        shape: &Shape,
        ptr: *mut ffi::PyObject,
        dict_type: *mut ffi::PyTypeObject,
        list_type: *mut ffi::PyTypeObject,
        tuple_type: *mut ffi::PyTypeObject,
    ) -> bool {
        // SAFETY: the caller's: `ptr` is live and nothing runs Python code,
        // so every item read here is a borrowed reference of a live
        // container and stays live for the step that reads it; the
        // recursion follows the shape, which the annotation bounds.
        unsafe {
            let kind = ffi::Py_TYPE(ptr);
            match shape {
                Shape::Members(members) => {
                    kind == dict_type || known_instance(kind as usize, members) == Some(true)
                }
                Shape::Optional(inner) => {
                    ptr == ffi::Py_None() || fine(inner, ptr, dict_type, list_type, tuple_type)
                }
                Shape::Items(inner) => {
                    if kind == list_type {
                        let len = ffi::PyList_Size(ptr);
                        (0..len).all(|index| {
                            fine(
                                inner,
                                ffi::PyList_GetItem(ptr, index),
                                dict_type,
                                list_type,
                                tuple_type,
                            )
                        })
                    } else if kind == tuple_type {
                        let len = ffi::PyTuple_Size(ptr);
                        (0..len).all(|index| {
                            fine(
                                inner,
                                ffi::PyTuple_GetItem(ptr, index),
                                dict_type,
                                list_type,
                                tuple_type,
                            )
                        })
                    } else {
                        // Not a sequence: the exact check has the say.
                        false
                    }
                }
                Shape::Values(inner) => {
                    if kind != dict_type {
                        return false;
                    }
                    let (mut position, mut key, mut value) =
                        (0, std::ptr::null_mut(), std::ptr::null_mut());
                    while ffi::PyDict_Next(ptr, &mut position, &mut key, &mut value) != 0 {
                        if !fine(inner, value, dict_type, list_type, tuple_type) {
                            return false;
                        }
                    }
                    true
                }
            }
        }
    }

    let _ = json;
    let (mut position, mut key, mut value) = (0, std::ptr::null_mut(), std::ptr::null_mut());
    // SAFETY: `entries` is a live dict and nothing below runs Python code, so
    // the borrowed key and value stay valid for the step that reads them.
    unsafe {
        while ffi::PyDict_Next(entries.as_ptr(), &mut position, &mut key, &mut value) != 0 {
            if ffi::Py_TYPE(key) != str_type {
                continue;
            }
            let mut length: ffi::Py_ssize_t = 0;
            let text = ffi::PyUnicode_AsUTF8AndSize(key, &mut length);
            if text.is_null() {
                ffi::PyErr_Clear();
                return false;
            }
            let name = std::slice::from_raw_parts(text.cast::<u8>(), length as usize);
            if let Some((_, shape)) = plan
                .fields
                .iter()
                .find(|(field, _)| field.as_bytes() == name)
                && !fine(shape, value, dict_type, list_type, tuple_type)
            {
                return false;
            }
        }
    }
    true
}

/// Whether `value` meets `shape` everywhere under it. It allocates nothing, so
/// the common input, which meets it, pays for the walk and no more; an input
/// that does not is walked again by [`walk`], which records where.
fn meets(py: Python<'_>, shape: &Shape, value: &Bound<'_, PyAny>, json: bool) -> bool {
    match shape {
        Shape::Members(members) => {
            value.is_instance_of::<PyDict>()
                || (!json && is_instance_of_any(py, members, value))
                // The slowest question last: a `Mapping` that is not a `dict`.
                || is_mapping(value)
        }
        Shape::Optional(inner) => value.is_none() || meets(py, inner, value, json),
        Shape::Items(inner) => {
            if let Ok(list) = value.cast::<PyList>() {
                list.iter().all(|item| meets(py, inner, &item, json))
            } else if let Ok(items) = value.cast::<PyTuple>() {
                items.iter().all(|item| meets(py, inner, &item, json))
            } else {
                true
            }
        }
        Shape::Values(inner) => match value.cast::<PyDict>() {
            Ok(entries) => entries
                .iter()
                .all(|(_, item)| meets(py, inner, &item, json)),
            Err(_) => true,
        },
    }
}

/// Refuse, with pydantic's own error, a value under `input` that sits where
/// the model `model` declares a model and is neither a mapping nor an
/// instance of the declared class. `title` is the name the error is raised
/// under (the class called), `json` says `input` was read from JSON text.
pub(crate) fn check_nested(
    py: Python<'_>,
    title: Title<'_, '_>,
    model: &'static str,
    input: &Bound<'_, PyAny>,
    json: bool,
) -> PyResult<()> {
    check_nested_in(py, None, title, model, input, json)
}

/// [`check_nested`] with the class's own [`ClassChecks`], when it has them.
pub(crate) fn check_nested_in(
    py: Python<'_>,
    checks: Option<&ClassChecks>,
    title: Title<'_, '_>,
    model: &'static str,
    input: &Bound<'_, PyAny>,
    json: bool,
) -> PyResult<()> {
    let held;
    let plan = match checks {
        Some(checks) => checks.plan(model),
        None => {
            held = plan_of(model);
            &held
        }
    };
    if plan.fields.is_empty() {
        return Ok(());
    }
    let Ok(entries) = input.cast::<PyDict>() else {
        return Ok(());
    };
    if quickly_fine(plan, entries, json) {
        return Ok(());
    }
    // The input's own keys are the short list (a handful against the
    // model's many), so ask each of them whether it names a shaped field.
    if entries.iter().all(|(key, value)| {
        let Ok(key) = key.cast::<pyo3::types::PyString>() else {
            return true;
        };
        let Ok(text) = key.to_str() else {
            return true;
        };
        plan.fields
            .iter()
            .find(|(field, _)| *field == text)
            .is_none_or(|(_, shape)| meets(py, shape, &value, json))
    }) {
        return Ok(());
    }
    let mut refusals = Vec::new();
    let mut loc = Vec::new();
    for (field, shape) in &plan.fields {
        let Some(value) = entries.get_item(field)? else {
            continue;
        };
        loc.push(Step::Name(field));
        walk(py, shape, &value, &mut loc, json, &mut refusals)?;
        loc.pop();
    }
    if refusals.is_empty() {
        return Ok(());
    }
    Err(model_type_error(py, &title.text(), &refusals, json))
}

/// What the pin's annotation of a host field - a field the native value does
/// not hold, kept as the caller's object - refuses, read off the annotation.
#[derive(Clone, Copy)]
enum HostShape {
    /// `dict[str, ...]`: a mapping with text keys.
    TextKeyed,
    /// `tuple[...]`: a sequence, not text, not a mapping, not a scalar.
    Items,
    /// `Callable[...]`, `| None` when `optional`.
    Callable { optional: bool },
    /// A class (`| None` when `optional`): an instance only, which a JSON
    /// document cannot hold; the model checks the instance itself.
    Instance { optional: bool },
    /// Anything (`Any`).
    Anything,
}

fn host_shape(annotation: &str) -> HostShape {
    let (bare, optional) = match annotation.strip_suffix(" | None") {
        Some(bare) => (bare, true),
        None => (annotation, false),
    };
    if bare == "Any" {
        HostShape::Anything
    } else if bare.starts_with("dict[str,") {
        HostShape::TextKeyed
    } else if bare.starts_with("tuple[") {
        HostShape::Items
    } else if bare.starts_with("Callable[") {
        HostShape::Callable { optional }
    } else if bare.chars().all(|c| c.is_alphanumeric() || c == '_') {
        HostShape::Instance { optional }
    } else {
        HostShape::Anything
    }
}

/// The shape of every host field of every model, by model and field name.
fn host_shapes(py: Python<'_>) -> &HashMap<(&'static str, &'static str), HostShape> {
    static SHAPES: pyo3::sync::PyOnceLock<HashMap<(&'static str, &'static str), HostShape>> =
        pyo3::sync::PyOnceLock::new();
    SHAPES.get_or_init(py, || {
        let mut shapes = HashMap::new();
        for spec in MODELS.iter() {
            for field in spec.fields {
                shapes.insert((spec.name, field.name), host_shape(field.annotation));
            }
        }
        shapes
    })
}

/// Whether `value` is what a host field of `shape` takes (`json`: read out of
/// JSON text, where no object is an instance of a class).
fn host_admits(shape: HostShape, value: &Bound<'_, PyAny>, json: bool) -> PyResult<bool> {
    use pyo3::types::{PyBool, PyBytes, PyFloat, PyInt, PyString};
    Ok(match shape {
        HostShape::Anything => true,
        HostShape::TextKeyed => match value.cast::<PyDict>() {
            Ok(mapping) => mapping
                .keys()
                .iter()
                .all(|key| key.is_instance_of::<PyString>()),
            Err(_) => value.is_instance_of::<PyMapping>(),
        },
        HostShape::Items => {
            !(value.is_none()
                || value.is_instance_of::<PyString>()
                || value.is_instance_of::<PyBytes>()
                || value.is_instance_of::<PyBool>()
                || value.is_instance_of::<PyInt>()
                || value.is_instance_of::<PyFloat>()
                || value.is_instance_of::<PyDict>())
        }
        HostShape::Callable { optional } => (optional && value.is_none()) || value.is_callable(),
        HostShape::Instance { optional } => !json || (optional && value.is_none()),
    })
}

/// Refuse a host field the pin's annotation refuses. Serde never reads a host
/// field, so without this a value of the wrong type would be held as given
/// (`None` for a payload, a number for a predicate) where the pin refuses it.
/// The error is the model's refusal; the binding words it as the pin does.
pub(crate) fn check_host_in(
    py: Python<'_>,
    model: &'static str,
    host: &[&str],
    input: &Bound<'_, PyAny>,
    json: bool,
) -> PyResult<()> {
    if host.is_empty() {
        return Ok(());
    }
    let Ok(entries) = input.cast::<PyDict>() else {
        return Ok(());
    };
    let shapes = host_shapes(py);
    for name in host {
        let Some(value) = entries.get_item(*name)? else {
            continue;
        };
        let Some(shape) = shapes.get(&(model, *name)) else {
            continue;
        };
        if !host_admits(*shape, &value, json)? {
            return Err(crate::types::pydantic::pydantic_field_error(
                py,
                model,
                name,
                "Input should be a value of the field's declared type",
            ));
        }
    }
    Ok(())
}
