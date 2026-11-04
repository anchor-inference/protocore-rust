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
        let read = value.extract::<f64>()?;
        let stand_in = match read {
            read if read.is_nan() => 0.0,
            read if read > 0.0 => f64::MAX,
            _ => -f64::MAX,
        };
        copy.set_item(name, stand_in)?;
    }
    Ok(Some((copy, held)))
}
