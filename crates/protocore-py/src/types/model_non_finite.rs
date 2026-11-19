// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A float field given `inf`, `-inf` or `nan`.
//!
//! Pydantic's `float` takes all three unless a constraint says otherwise (no
//! field of the pin sets `allow_inf_nan`), and a constraint (`Gt`, `Ge`, `Lt`,
//! `Le`) judges them as numbers: `nan` fails every one, `inf` passes `Ge(0)`
//! and fails `Le(1)`. A document cannot carry them (JSON writes `null`), which
//! turned an `Optional` float into `None` and refused a required one.
//!
//! So the model base reads the constraints off the catalog, refuses with
//! Pydantic's own error what they refuse, and for the rest keeps the Python
//! object the caller gave as a host field (what the instance reads, dumps and
//! compares) while the document carries the nearest finite number, so the Rust
//! value is a number too: the largest float for an infinity, zero for `nan`.
//! Only a value given directly under its field is met; a float inside a
//! container is not.

use std::cell::RefCell;
use std::rc::Rc;

use pyo3::prelude::*;
use pyo3::types::{PyDict, PyFloat, PyList, PyTuple};

use crate::types::model_catalog::MODELS;
use crate::types::model_input::{ByAddress, ClassChecks};

#[derive(Clone, Copy)]
enum Bound_ {
    Gt(f64),
    Ge(f64),
    Lt(f64),
    Le(f64),
}

impl Bound_ {
    fn parse(text: &str) -> Option<Self> {
        let (kind, rest) = text.split_once('(')?;
        let value: f64 = rest.strip_suffix(')')?.trim().parse().ok()?;
        Some(match kind {
            "Gt" => Self::Gt(value),
            "Ge" => Self::Ge(value),
            "Lt" => Self::Lt(value),
            "Le" => Self::Le(value),
            _ => return None,
        })
    }

    /// Pydantic's error type, constraint key and limit for this bound, when
    /// `value` does not meet it.
    fn refuses(self, value: f64) -> Option<(&'static str, &'static str, f64)> {
        use std::cmp::Ordering::{Equal, Greater, Less};
        // `nan` is ordered against nothing, so it meets no bound.
        let order = |limit: f64| value.partial_cmp(&limit);
        match self {
            Self::Gt(limit) if order(limit) != Some(Greater) => Some(("greater_than", "gt", limit)),
            Self::Ge(limit) if !matches!(order(limit), Some(Greater | Equal)) => {
                Some(("greater_than_equal", "ge", limit))
            }
            Self::Lt(limit) if order(limit) != Some(Less) => Some(("less_than", "lt", limit)),
            Self::Le(limit) if !matches!(order(limit), Some(Less | Equal)) => {
                Some(("less_than_equal", "le", limit))
            }
            _ => None,
        }
    }
}

pub(crate) struct FloatField {
    name: &'static str,
    bounds: Vec<Bound_>,
}

thread_local! {
    // By the address of the model's name, a literal that lives as long as the
    // program: no text to hash on the path of every construction.
    static FIELDS: RefCell<ByAddress<(String, Rc<Vec<FloatField>>)>> = RefCell::new(ByAddress::default());
}

/// The fields of `model` the catalog declares `float` or `float | None`, with
/// their bounds.
pub(crate) fn float_fields(model: &str) -> Rc<Vec<FloatField>> {
    if let Some(known) = FIELDS.with(|all| {
        all.borrow()
            .get(&(model.as_ptr() as usize))
            .filter(|(name, _)| name == model)
            .map(|(_, fields)| fields.clone())
    }) {
        return known;
    }
    let found: Vec<FloatField> = MODELS
        .iter()
        .find(|spec| spec.name == model)
        .map(|spec| {
            spec.fields
                .iter()
                .filter(|field| matches!(field.annotation, "float" | "float | None"))
                .map(|field| FloatField {
                    name: field.name,
                    bounds: {
                        // The order Pydantic's float validator checks them in.
                        let mut bounds: Vec<Bound_> = field
                            .metadata
                            .iter()
                            .filter_map(|m| Bound_::parse(m))
                            .collect();
                        bounds.sort_by_key(|bound| match bound {
                            Bound_::Le(_) => 0,
                            Bound_::Lt(_) => 1,
                            Bound_::Ge(_) => 2,
                            Bound_::Gt(_) => 3,
                        });
                        bounds
                    },
                })
                .collect()
        })
        .unwrap_or_default();
    let found = Rc::new(found);
    FIELDS.with(|all| {
        all.borrow_mut()
            .insert(model.as_ptr() as usize, (model.to_string(), found.clone()))
    });
    found
}

/// A non-finite float met under a field, held as the caller gave it.
pub(crate) type Held<'py> = Vec<(String, Bound<'py, PyAny>)>;

/// The input of a constructor or validator with each non-finite float field
/// put right: `None` when it has none. Otherwise a copy of the input with the
/// finite stand-ins in, and the objects the caller gave for the host to hold;
/// a value a constraint refuses is Pydantic's `ValidationError`.
pub(crate) fn split<'py>(
    py: Python<'py>,
    checks: Option<&ClassChecks>,
    model: &str,
    title: &str,
    input: &Bound<'py, PyAny>,
) -> PyResult<Option<(Bound<'py, PyDict>, Held<'py>)>> {
    let held;
    let fields = match checks {
        Some(checks) => checks.floats(model),
        None => {
            held = float_fields(model);
            &held
        }
    };
    if fields.is_empty() {
        return Ok(None);
    }
    let Ok(mapping) = input.cast::<PyDict>() else {
        return Ok(None);
    };
    let mut held: Held<'py> = Vec::new();
    let mut refused: Vec<(
        &'static str,
        Bound<'py, PyAny>,
        &'static str,
        &'static str,
        f64,
    )> = Vec::new();
    for field in fields.iter() {
        let Some(value) = mapping.get_item(field.name)? else {
            continue;
        };
        let Ok(number) = value.cast_exact::<PyFloat>() else {
            continue;
        };
        let read = number.value();
        if read.is_finite() {
            continue;
        }
        match field.bounds.iter().find_map(|bound| bound.refuses(read)) {
            Some((kind, key, limit)) => refused.push((field.name, value.clone(), kind, key, limit)),
            None => held.push((field.name.to_string(), value.clone())),
        }
    }
    if !refused.is_empty() {
        let lines = PyList::empty(py);
        for (name, value, kind, key, limit) in refused {
            let line = PyDict::new(py);
            line.set_item("type", kind)?;
            line.set_item("loc", PyTuple::new(py, [name])?)?;
            line.set_item("input", value)?;
            let ctx = PyDict::new(py);
            ctx.set_item(key, limit)?;
            line.set_item("ctx", ctx)?;
            lines.append(line)?;
        }
        let raised = py
            .import("pydantic_core")?
            .getattr("ValidationError")?
            .call_method1("from_exception_data", (title, lines))?;
        return Err(PyErr::from_value(raised));
    }
    if held.is_empty() {
        return Ok(None);
    }
    let copy = mapping.copy()?;
    for (name, value) in &held {
        copy.set_item(name, stand_in(value)?.unwrap_or_default())?;
    }
    Ok(Some((copy, held)))
}

/// Whether the annotation names a container that may hold a float: the fields
/// whose values the reference keeps as given, whatever floats they carry.
fn holds_floats(annotation: &str) -> Option<bool> {
    if annotation.contains("Callable") || annotation.contains("Literal") {
        return None;
    }
    let typed_floats = annotation.contains("float")
        && ["list[", "tuple[", "dict[", "Sequence[", "Mapping["]
            .iter()
            .any(|container| annotation.contains(container));
    if typed_floats {
        return Some(true);
    }
    annotation.contains("Any").then_some(false)
}

fn contains_non_finite(value: &Bound<'_, PyAny>, depth: usize) -> PyResult<bool> {
    crate::rt::depth::level(value.py(), c" while reading a value", || {
        if depth >= protocore::constants::MAX_DATA_NESTING_DEPTH {
            return Ok(false);
        }
        if value.is_instance_of::<PyFloat>() {
            return Ok(!value.extract::<f64>()?.is_finite());
        }
        if let Ok(dict) = value.cast::<PyDict>() {
            for (_, item) in dict.iter() {
                if contains_non_finite(&item, depth + 1)? {
                    return Ok(true);
                }
            }
            return Ok(false);
        }
        if value.is_instance_of::<PyList>() || value.is_instance_of::<PyTuple>() {
            for item in value.try_iter()? {
                if contains_non_finite(&item?, depth + 1)? {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    })
}

/// The data of `value` with each non-finite float replaced: by `null` where
/// the field takes any data, by the nearest finite number where it is typed as
/// numbers.
fn finite_copy<'py>(
    py: Python<'py>,
    value: &Bound<'py, PyAny>,
    numbers: bool,
    depth: usize,
) -> PyResult<Bound<'py, PyAny>> {
    crate::rt::depth::level(py, c" while copying a value", || {
        if depth >= protocore::constants::MAX_DATA_NESTING_DEPTH {
            return Ok(value.clone());
        }
        if value.is_instance_of::<PyFloat>() {
            let read = value.extract::<f64>()?;
            if read.is_finite() {
                return Ok(value.clone());
            }
            if !numbers {
                return Ok(py.None().into_bound(py));
            }
            // Within `f32` as well: a list of floats may be held as `f32`.
            let stand_in = match read {
                read if read.is_nan() => 0.0,
                read if read > 0.0 => f64::from(f32::MAX),
                _ => -f64::from(f32::MAX),
            };
            return Ok(PyFloat::new(py, stand_in).into_any());
        }
        if let Ok(dict) = value.cast::<PyDict>() {
            let copy = PyDict::new(py);
            for (key, item) in dict.iter() {
                copy.set_item(key, finite_copy(py, &item, numbers, depth + 1)?)?;
            }
            return Ok(copy.into_any());
        }
        if value.is_instance_of::<PyList>() || value.is_instance_of::<PyTuple>() {
            let copy = PyList::empty(py);
            for item in value.try_iter()? {
                copy.append(finite_copy(py, &item?, numbers, depth + 1)?)?;
            }
            return Ok(copy.into_any());
        }
        Ok(value.clone())
    })
}

/// The input of a model whose container fields carry a non-finite float,
/// which the document cannot hold: a copy with finite stand-ins in, and the
/// objects the caller gave for the host to hold. Pydantic keeps the float in
/// a `dict[str, Any]` (or any such field) and reads it back; `None` when no
/// field of the model has one.
pub(crate) fn hold_in_containers<'py>(
    py: Python<'py>,
    model: &str,
    input: &Bound<'py, PyAny>,
) -> PyResult<Option<(Bound<'py, PyDict>, Held<'py>)>> {
    let Ok(mapping) = input.cast::<PyDict>() else {
        return Ok(None);
    };
    let Some(spec) = MODELS.iter().find(|spec| spec.name == model) else {
        return Ok(None);
    };
    let mut held: Held<'py> = Vec::new();
    let mut copy: Option<Bound<'py, PyDict>> = None;
    for field in spec.fields.iter() {
        let Some(numbers) = holds_floats(field.annotation) else {
            continue;
        };
        let Some(value) = mapping.get_item(field.name)? else {
            continue;
        };
        if !contains_non_finite(&value, 0)? {
            continue;
        }
        let stood_in = finite_copy(py, &value, numbers, 0)?;
        let target = match &copy {
            Some(copy) => copy.clone(),
            None => {
                let fresh = mapping.copy()?;
                copy = Some(fresh.clone());
                fresh
            }
        };
        target.set_item(field.name, stood_in)?;
        held.push((field.name.to_string(), value));
    }
    Ok(copy.map(|copy| (copy, held)))
}

/// The finite number the document carries for a float field the caller gave
/// `inf`, `-inf` or `nan`: `None` for anything else.
pub(crate) fn stand_in(value: &Bound<'_, PyAny>) -> PyResult<Option<f64>> {
    let Ok(number) = value.cast_exact::<PyFloat>() else {
        return Ok(None);
    };
    let read = number.value();
    Ok(match read {
        read if read.is_finite() => None,
        read if read.is_nan() => Some(0.0),
        read if read > 0.0 => Some(f64::MAX),
        _ => Some(-f64::MAX),
    })
}

/// The copy of what a field of `model` holds with finite stand-ins in, when
/// it is a container the reference keeps as given and a non-finite float is
/// in it: `None` when there is none to put right.
pub(crate) fn contained_stand_in<'py>(
    py: Python<'py>,
    model: &str,
    field: &str,
    value: &Bound<'py, PyAny>,
) -> PyResult<Option<Bound<'py, PyAny>>> {
    let Some(spec) = MODELS.iter().find(|spec| spec.name == model) else {
        return Ok(None);
    };
    let Some(numbers) = spec
        .fields
        .iter()
        .find(|declared| declared.name == field)
        .and_then(|declared| holds_floats(declared.annotation))
    else {
        return Ok(None);
    };
    if !contains_non_finite(value, 0)? {
        return Ok(None);
    }
    finite_copy(py, value, numbers, 0).map(Some)
}

/// Whether `field` of `model` is declared as a float or as containers of
/// floats (not `Any`): Pydantic writes a non-finite one as it is in a dump
/// that is Python objects, JSON mode included.
pub(crate) fn typed_as_floats(model: &str, field: &str) -> bool {
    MODELS
        .iter()
        .find(|spec| spec.name == model)
        .and_then(|spec| spec.fields.iter().find(|declared| declared.name == field))
        .is_some_and(|declared| {
            matches!(declared.annotation, "float" | "float | None")
                || holds_floats(declared.annotation) == Some(true)
        })
}
