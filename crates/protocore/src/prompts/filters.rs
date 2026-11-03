// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Jinja2's filters that read an attribute of every item (`attribute=`):
//! `map`, `sort`, `unique`, `min`, `max`, `sum`, `groupby`, `selectattr`,
//! `rejectattr` (and `join`, in `env.rs`).
//!
//! Jinja2 reads the attribute with `make_attrgetter`: for each part of the
//! dotted path `environment.getitem(item, part)` (the item, then the
//! attribute), and an item that has none is `StrictUndefined`, which raises
//! `UndefinedError` as soon as the filter compares, hashes, adds or prints it.
//! MiniJinja's filters skip such an item or sort it first instead, without an
//! error. The filters here find the attribute of every item first, as Jinja2
//! does, raise Jinja2's `UndefinedError` (`'str object' has no attribute
//! 'x'`) where Jinja2's filter would, and then hand the items to the
//! engine's filter.

use std::borrow::Cow;

use minijinja::value::{Kwargs, Rest, ValueOrKwargs};
use minijinja::{Error, ErrorKind, State, Value};

use super::env::MISSING_TAG;
use super::value::{Invalid, py_type_name, str_repr};

/// Tests Jinja2's `select`-like filters can apply to a `StrictUndefined`
/// without raising: they never read it.
const TESTS_OF_UNDEFINED: &[&str] = &[
    "defined",
    "undefined",
    "none",
    "string",
    "number",
    "integer",
    "float",
    "boolean",
    "false",
    "true",
    "mapping",
    "callable",
    "sameas",
];

/// The items fewer than which a sort or a `min` / `max` compares nothing
/// (Python's `sorted` and `min` never call a comparison on one item).
const FEWEST_COMPARED: usize = 2;

/// One part of a Jinja2 attribute path: a name, or an index (a part made of
/// digits, or an integer `attribute=`).
enum Part {
    Name(String),
    Index(i64),
}

/// Jinja2's `_prepare_attribute_parts`.
fn parts(attribute: &Value) -> Result<Vec<Part>, Error> {
    if let Some(index) = attribute.as_i64() {
        return Ok(vec![Part::Index(index)]);
    }
    let Some(text) = attribute.as_str() else {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "an attribute path must be a string or an integer",
        ));
    };
    Ok(text
        .split('.')
        .map(|part| match part.parse::<i64>() {
            Ok(index) if part.bytes().all(|b| b.is_ascii_digit()) => Part::Index(index),
            _ => Part::Name(part.to_string()),
        })
        .collect())
}

/// What `environment.getitem(value, part)` finds, or the error the
/// `StrictUndefined` it gives raises when the filter uses it.
fn get_part(value: &Value, part: &Part) -> Result<Result<Value, Error>, Error> {
    let found = match part {
        Part::Index(index) => value.get_item(&Value::from(*index)).ok(),
        Part::Name(name) => {
            let item = value
                .get_item(&Value::from(name.as_str()))
                .ok()
                .filter(|v| !v.is_undefined());
            match item {
                Some(item) => Some(item),
                None => Some(value.get_attr(name)?),
            }
        }
    };
    match found {
        Some(found) if !found.is_undefined() || Invalid::is(&found) => Ok(Ok(found)),
        _ => {
            let what = match part {
                Part::Name(name) => format!("has no attribute {}", str_repr(name)),
                Part::Index(index) => format!("has no element {index}"),
            };
            Ok(Err(Error::new(
                ErrorKind::UndefinedError,
                format!("{MISSING_TAG}{} {what}", str_repr(&py_type_name(value))),
            )))
        }
    }
}

/// Jinja2's `make_attrgetter(environment, attribute, default=default)`
/// applied to `item`: the value at the path, or (`Err` inside) the error
/// the undefined it ends at raises when used. With a `default`, a part that
/// is missing is the default and the path goes on from it, as in Jinja2.
pub(crate) fn attrgetter(
    item: &Value,
    attribute: &Value,
    default: Option<&Value>,
) -> Result<Result<Value, Error>, Error> {
    let mut current = item.clone();
    for part in parts(attribute)? {
        current = match get_part(&current, &part)? {
            Ok(found) => found,
            Err(missing) => match default {
                Some(default) => default.clone(),
                None => return Ok(Err(missing)),
            },
        };
    }
    Ok(Ok(current))
}

/// The items of `value`, each with the value at `attribute` (comma-separated
/// paths for `sort`), as the filter will use them; the error of the first
/// item that has none, when the filter would use it (`raise_from`: how many
/// items there must be for that).
fn checked_items(
    value: Value,
    attribute: &Value,
    composite: bool,
    raise_from: usize,
) -> Result<Value, Error> {
    let items: Vec<Value> = value.try_iter()?.collect();
    let paths: Vec<Value> = match (composite, attribute.as_str()) {
        (true, Some(text)) => text
            .split(',')
            .map(str::trim)
            .filter(|p| !p.is_empty())
            .map(Value::from)
            .collect(),
        _ => vec![attribute.clone()],
    };
    if items.len() >= raise_from {
        for item in &items {
            for path in &paths {
                attrgetter(item, path, None)??;
            }
        }
    }
    Ok(Value::from(items))
}

/// `map`: `attribute=` reads every item's attribute (or `default=`).
pub(crate) fn filter_map(
    state: &mut State,
    value: Value,
    args: Rest<ValueOrKwargs>,
) -> Result<Vec<Value>, Error> {
    let kwargs = args
        .0
        .last()
        .filter(|v| v.is_kwargs())
        .map(|v| (**v).clone());
    let attribute = match &kwargs {
        Some(kwargs) => kwargs
            .get_attr("attribute")
            .ok()
            .filter(|v| !v.is_undefined()),
        None => None,
    };
    let Some(attribute) = attribute else {
        return minijinja::filters::map(state, value, args);
    };
    let default = kwargs
        .as_ref()
        .and_then(|k| k.get_attr("default").ok())
        .filter(|v| !v.is_undefined());
    let mut out = Vec::new();
    for item in value.try_iter()? {
        out.push(attrgetter(&item, &attribute, default.as_ref())??);
    }
    Ok(out)
}

/// `sort`.
pub(crate) fn filter_sort(state: &State, value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let value = match kwargs.peek::<Option<Value>>("attribute")? {
        Some(attribute) => checked_items(value, &attribute, true, FEWEST_COMPARED)?,
        None => value,
    };
    minijinja::filters::sort(state, value, kwargs)
}

/// `unique` (every key is hashed, so one item is enough to raise).
pub(crate) fn filter_unique(state: &State, value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let value = match kwargs.peek::<Option<Value>>("attribute")? {
        Some(attribute) => checked_items(value, &attribute, false, 1)?,
        None => value,
    };
    minijinja::filters::unique(state, value, kwargs)
}

/// `min`.
pub(crate) fn filter_min(state: &State, value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let value = match kwargs.peek::<Option<Value>>("attribute")? {
        Some(attribute) => checked_items(value, &attribute, false, FEWEST_COMPARED)?,
        None => value,
    };
    minijinja::filters::min(state, value, kwargs)
}

/// `max`.
pub(crate) fn filter_max(state: &State, value: Value, kwargs: Kwargs) -> Result<Value, Error> {
    let value = match kwargs.peek::<Option<Value>>("attribute")? {
        Some(attribute) => checked_items(value, &attribute, false, FEWEST_COMPARED)?,
        None => value,
    };
    minijinja::filters::max(state, value, kwargs)
}

/// `sum` (every value is added to the start, so one item is enough).
pub(crate) fn filter_sum(
    state: &State,
    value: Value,
    attribute: Option<&str>,
    start: Option<Value>,
    kwargs: Kwargs,
) -> Result<Value, Error> {
    let path = match attribute {
        Some(attribute) => Some(Value::from(attribute)),
        None => kwargs.peek::<Option<Value>>("attribute")?,
    };
    let value = match &path {
        Some(path) => checked_items(value, path, false, 1)?,
        None => value,
    };
    minijinja::filters::sum(state, value, attribute, start, kwargs)
}

/// `groupby` (the grouper of each item is compared or printed).
pub(crate) fn filter_groupby(
    value: Value,
    attribute: Option<&str>,
    kwargs: Kwargs,
) -> Result<Value, Error> {
    let path = match attribute {
        Some(attribute) => Some(Value::from(attribute)),
        None => kwargs.peek::<Option<Value>>("attribute")?,
    };
    let defaulted = kwargs
        .peek::<Option<Value>>("default")?
        .is_some_and(|v| !v.is_none());
    let value = match &path {
        Some(path) if !defaulted => checked_items(value, path, false, 1)?,
        _ => value,
    };
    minijinja::filters::groupby(value, attribute, kwargs)
}

/// Whether Jinja2's test `name` reads the undefined a missing attribute is.
fn test_reads_undefined(name: Option<&str>) -> bool {
    !name.is_some_and(|name| TESTS_OF_UNDEFINED.contains(&name))
}

fn checked_select(value: Value, attr: &str, test_name: Option<&str>) -> Result<Value, Error> {
    if test_reads_undefined(test_name) {
        checked_items(value, &Value::from(attr), false, 1)
    } else {
        Ok(value)
    }
}

/// `selectattr`.
pub(crate) fn filter_selectattr(
    state: &mut State,
    value: Value,
    attr: Cow<'_, str>,
    test_name: Option<Cow<'_, str>>,
    args: Rest<ValueOrKwargs>,
) -> Result<Vec<Value>, Error> {
    let value = checked_select(value, &attr, test_name.as_deref())?;
    minijinja::filters::selectattr(state, value, attr, test_name, args)
}

/// `rejectattr`.
pub(crate) fn filter_rejectattr(
    state: &mut State,
    value: Value,
    attr: Cow<'_, str>,
    test_name: Option<Cow<'_, str>>,
    args: Rest<ValueOrKwargs>,
) -> Result<Vec<Value>, Error> {
    let value = checked_select(value, &attr, test_name.as_deref())?;
    minijinja::filters::rejectattr(state, value, attr, test_name, args)
}
