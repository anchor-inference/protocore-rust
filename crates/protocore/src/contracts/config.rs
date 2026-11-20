// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/config.py @ 0e80b0c: the data half.
//!
//! The descriptor of one tunable value ([`SpecData`]): its wire shape, its
//! bounds, its enumeration, and the two readings every store needs - a
//! stored string read as the declared shape ([`coerce`]) and one value
//! checked against its own descriptor ([`validate_value`]). The structural
//! rules of relationships and groups are here too. What holds a host's live
//! objects (an annotation, a predicate, a default of any type) is the
//! binding's.
//!
//! Messages are the reference's, number formatting included: a float is
//! written as Python's `str(float)` writes it.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The wire shape of a constant's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum ConstantKind {
    /// An integer.
    Int,
    /// A float.
    Float,
    /// A boolean.
    Bool,
    /// A string.
    Str,
    /// Any JSON value.
    Json,
}

/// The words a stored boolean may be written with.
pub const TRUE_WORDS: [&str; 4] = ["1", "true", "yes", "on"];
/// The words a boolean constant reads as false, compared lower-cased.
pub const FALSE_WORDS: [&str; 4] = ["0", "false", "no", "off"];

/// Key of the group holding the loop's own thresholds.
pub const LOOP_GROUP_KEY: &str = "loop";

/// The descriptor facets a declaring model may state for itself.
pub const DECLARED_FACETS: [&str; 5] = [
    "category",
    "unit",
    "zero_means_unlimited",
    "editable",
    "not_a_lever",
];

/// The five overhead budgets whose fractions must leave room for history.
pub const OVERHEAD_RATIO_FIELDS: [&str; 5] = [
    "system_prompt_max_ratio",
    "skill_index_budget_ratio",
    "loaded_skills_ratio",
    "tool_definitions_ratio",
    "user_context_ratio",
];

/// Everything of a descriptor but the live annotation and the default.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct SpecData {
    /// The constant's name.
    pub name: String,
    /// The wire shape of its value.
    pub kind: ConstantKind,
    /// The annotation as the reference spells it, when it is not the kind's own.
    #[serde(default)]
    pub annotation_repr: Option<String>,
    /// What the constant does, for the operator's editor.
    #[serde(default)]
    pub description: String,
    /// The group the editor lists it under.
    pub group: String,
    /// The part of the runtime that reads it.
    pub owner: String,
    /// The unit of its value (`tokens`, `seconds`, ...), when it has one.
    #[serde(default)]
    pub unit: Option<String>,
    /// The smallest value accepted, when bounded below.
    #[serde(default)]
    pub minimum: Option<f64>,
    /// The largest value accepted, when bounded above.
    #[serde(default)]
    pub maximum: Option<f64>,
    /// Whether the minimum itself is refused.
    #[serde(default)]
    pub exclusive_minimum: bool,
    /// Whether the maximum itself is refused.
    #[serde(default)]
    pub exclusive_maximum: bool,
    /// The only values accepted, when the constant is an enumeration.
    #[serde(default)]
    pub allowed_values: Option<Vec<String>>,
    /// Whether zero means "no limit" rather than zero.
    #[serde(default)]
    pub zero_means_unlimited: bool,
    /// Whether an operator may change it.
    #[serde(default = "editable_by_default")]
    pub editable: bool,
    /// Why changing it does not tune the runtime, when it is not a lever.
    #[serde(default)]
    pub not_a_lever: Option<String>,
    /// The category of the editor's catalogue, when it has one.
    #[serde(default)]
    pub category: Option<String>,
}

fn editable_by_default() -> bool {
    true
}

const AT_LEAST_ONE_CHARACTER: &str = "String should have at least 1 character";

impl SpecData {
    /// Whether this constant is offered to an operator at all.
    pub fn has_catalogue_row(&self) -> bool {
        self.not_a_lever.is_none()
    }

    /// The reference's field constraints and `_validate_descriptor`.
    pub fn validate(&self) -> Result<(), String> {
        for (field, value) in [
            ("name", &self.name),
            ("group", &self.group),
            ("owner", &self.owner),
        ] {
            if value.is_empty() {
                return Err(format!("{field}: {AT_LEAST_ONE_CHARACTER}"));
            }
        }
        let name = &self.name;
        if let Some(reason) = &self.not_a_lever {
            if reason.trim().is_empty() {
                return Err(format!(
                    "{name}: not_a_lever must carry a reason, not an empty string"
                ));
            }
            if self.editable {
                return Err(format!(
                    "{name}: a constant with no catalogue row cannot also be editable"
                ));
            }
        }
        if let (Some(minimum), Some(maximum)) = (self.minimum, self.maximum)
            && minimum > maximum
        {
            return Err(format!("{name}: minimum must be <= maximum"));
        }
        if self.exclusive_minimum && self.minimum.is_none() {
            return Err(format!(
                "{name}: exclusive_minimum has no meaning without a minimum"
            ));
        }
        if self.exclusive_maximum && self.maximum.is_none() {
            return Err(format!(
                "{name}: exclusive_maximum has no meaning without a maximum"
            ));
        }
        if let Some(allowed) = &self.allowed_values {
            if allowed.is_empty() {
                return Err(format!(
                    "{name}: allowed_values must be a non-empty set when present"
                ));
            }
            let mut seen = allowed.clone();
            seen.sort();
            seen.dedup();
            if seen.len() != allowed.len() {
                return Err(format!("{name}: allowed_values must not repeat a value"));
            }
        }
        Ok(())
    }
}

/// A stored string read as a constant's declared shape. `Ok(None)`: nothing
/// stored (`None` or the empty string). A `json` value is returned as the
/// document; text as itself.
pub fn coerce(kind: ConstantKind, name: &str, raw: Option<&str>) -> Result<Option<Value>, String> {
    let Some(raw) = raw.filter(|raw| !raw.is_empty()) else {
        return Ok(None);
    };
    let quoted = python_str_repr(raw);
    match kind {
        ConstantKind::Bool => {
            let lowered = raw.trim().to_lowercase();
            if TRUE_WORDS.contains(&lowered.as_str()) {
                Ok(Some(Value::Bool(true)))
            } else if FALSE_WORDS.contains(&lowered.as_str()) {
                Ok(Some(Value::Bool(false)))
            } else {
                Err(format!("{name}: {quoted} is not a boolean"))
            }
        }
        ConstantKind::Int => crate::contracts::types::lax::python_int(raw)
            .map(|int| Some(Value::from(int)))
            .ok_or_else(|| format!("{name}: {quoted} is not an integer")),
        ConstantKind::Float => crate::contracts::types::lax::python_float(raw)
            .and_then(serde_json::Number::from_f64)
            .map(|number| Some(Value::Number(number)))
            .ok_or_else(|| format!("{name}: {quoted} is not a number")),
        ConstantKind::Json => serde_json::from_str(raw)
            .map(Some)
            .map_err(|_| format!("{name}: {quoted} is not valid JSON")),
        ConstantKind::Str => Ok(Some(Value::String(raw.to_string()))),
    }
}

/// A value as the binding hands it over for a check: its shape as Python
/// names it, and the number or text it carries.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum Checked<'a> {
    /// A Python `bool`.
    Bool(bool),
    /// A Python `int`.
    Int(i64),
    /// A Python `float`.
    Float(f64),
    /// A Python `str`.
    Str(&'a str),
    /// Anything else, with the name of its type.
    Other(&'a str),
}

impl Checked<'_> {
    fn shape(&self) -> &str {
        match self {
            Self::Bool(_) => "bool",
            Self::Int(_) => "int",
            Self::Float(_) => "float",
            Self::Str(_) => "str",
            Self::Other(shape) => shape,
        }
    }
}

/// What a check accepted: the value as the reference returns it - a float
/// constant returns `float(value)`, every other one the value as given.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Accepted {
    /// The value as it was given.
    AsGiven,
    /// The value converted to a float.
    Float(f64),
}

/// One value against its own descriptor: shape, bounds, enumeration.
pub fn validate_value(spec: &SpecData, value: &Checked<'_>) -> Result<Accepted, String> {
    let name = &spec.name;
    match spec.kind {
        ConstantKind::Bool => match value {
            Checked::Bool(_) => Ok(Accepted::AsGiven),
            other => Err(format!("{name}: expected a boolean, got {}", other.shape())),
        },
        ConstantKind::Int => match value {
            Checked::Int(int) => {
                within_bounds(spec, int_as_f64(*int), &int.to_string())?;
                Ok(Accepted::AsGiven)
            }
            other => Err(format!(
                "{name}: expected an integer, got {}",
                other.shape()
            )),
        },
        ConstantKind::Float => {
            let number = match value {
                Checked::Int(int) => int_as_f64(*int),
                Checked::Float(float) => *float,
                other => return Err(format!("{name}: expected a number, got {}", other.shape())),
            };
            within_bounds(spec, number, &python_float_repr(number))?;
            Ok(Accepted::Float(number))
        }
        ConstantKind::Str => match value {
            Checked::Str(text) => {
                if let Some(allowed) = &spec.allowed_values
                    && !allowed.iter().any(|candidate| candidate == text)
                {
                    return Err(format!(
                        "{name}: {} is not one of {}",
                        python_str_repr(text),
                        allowed.join(", ")
                    ));
                }
                Ok(Accepted::AsGiven)
            }
            other => Err(format!("{name}: expected a string, got {}", other.shape())),
        },
        ConstantKind::Json => Ok(Accepted::AsGiven),
    }
}

/// An int compared with a float bound, as Python compares them. Exact for
/// every int a store holds (below 2^53).
#[allow(clippy::cast_precision_loss)]
fn int_as_f64(int: i64) -> f64 {
    int as f64
}

fn within_bounds(spec: &SpecData, value: f64, written: &str) -> Result<(), String> {
    let name = &spec.name;
    if let Some(minimum) = spec.minimum {
        let bound = python_float_repr(minimum);
        if spec.exclusive_minimum && value <= minimum {
            return Err(format!("{name}: {written} must be > {bound}"));
        }
        if !spec.exclusive_minimum && value < minimum {
            return Err(format!("{name}: {written} must be >= {bound}"));
        }
    }
    if let Some(maximum) = spec.maximum {
        let bound = python_float_repr(maximum);
        if spec.exclusive_maximum && value >= maximum {
            return Err(format!("{name}: {written} must be < {bound}"));
        }
        if !spec.exclusive_maximum && value > maximum {
            return Err(format!("{name}: {written} must be <= {bound}"));
        }
    }
    Ok(())
}

/// A relationship's structural rules (`_Invariant._validate_invariant`).
pub fn validate_invariant(key: &str, message: &str, fields: &[String]) -> Result<(), String> {
    if key.is_empty() {
        return Err(format!("key: {AT_LEAST_ONE_CHARACTER}"));
    }
    if message.is_empty() {
        return Err(format!("message: {AT_LEAST_ONE_CHARACTER}"));
    }
    if fields.len() < 2 {
        return Err(format!(
            "{key}: a relationship relates at least two constants"
        ));
    }
    if has_repeat(fields) {
        return Err(format!("{key}: a constant is related to itself"));
    }
    Ok(())
}

/// A cross-group relationship's span (`CrossGroupInvariant._validate_span`).
pub fn validate_span(key: &str, groups: &[String]) -> Result<(), String> {
    if groups.len() < 2 {
        return Err(format!(
            "{key}: a cross-group relationship spans at least two groups"
        ));
    }
    if has_repeat(groups) {
        return Err(format!("{key}: a group is listed twice"));
    }
    Ok(())
}

fn has_repeat(items: &[String]) -> bool {
    let mut seen: Vec<&String> = items.iter().collect();
    seen.sort();
    seen.dedup();
    seen.len() != items.len()
}

/// A group's structural rules (`ConstantGroup._validate_group`): every spec
/// declared once and naming this group, every relationship once and over
/// constants this group owns. `specs` is `(name, group)`, `invariants`
/// `(key, fields)`.
pub fn validate_group(
    key: &str,
    owner: &str,
    specs: &[(String, String)],
    invariants: &[(String, Vec<String>)],
) -> Result<(), String> {
    if key.is_empty() {
        return Err(format!("key: {AT_LEAST_ONE_CHARACTER}"));
    }
    if owner.is_empty() {
        return Err(format!("owner: {AT_LEAST_ONE_CHARACTER}"));
    }
    let mut seen: Vec<&str> = Vec::with_capacity(specs.len());
    for (name, group) in specs {
        if seen.contains(&name.as_str()) {
            return Err(format!(
                "{key}: constant {} is declared twice",
                python_str_repr(name)
            ));
        }
        seen.push(name);
        if group != key {
            return Err(format!(
                "{key}: constant {} declares group {}",
                python_str_repr(name),
                python_str_repr(group)
            ));
        }
    }
    let mut keys: Vec<&str> = Vec::new();
    for (invariant, fields) in invariants {
        if keys.contains(&invariant.as_str()) {
            return Err(format!(
                "{key}: relationship {} is declared twice",
                python_str_repr(invariant)
            ));
        }
        keys.push(invariant);
        let mut foreign: Vec<&str> = fields
            .iter()
            .map(String::as_str)
            .filter(|field| !seen.contains(field))
            .collect();
        foreign.sort_unstable();
        foreign.dedup();
        if !foreign.is_empty() {
            return Err(format!(
                "{key}: relationship {} relates constants this group does not own: {}",
                python_str_repr(invariant),
                foreign.join(", ")
            ));
        }
    }
    Ok(())
}

/// `repr(text)` as Python writes a `str`: single quotes unless the text
/// holds one and no double quote.
pub fn python_str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for ch in text.chars() {
        match ch {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32))
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(value)` as Python writes a float: the shortest digits that read
/// back, positional between 1e-4 and 1e16, scientific (`1e-05`, `1e+16`)
/// outside, `.0` on an integral positional value.
pub fn python_float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        }
        .to_string();
    }
    // Rust's `{:e}` writes the shortest round-tripping digits as d.ddde±x.
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific.split_once('e').unwrap_or((&scientific, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let negative = mantissa.starts_with('-');
    let digits: String = mantissa.chars().filter(char::is_ascii_digit).collect();
    let sign = if negative { "-" } else { "" };
    if !(-4..16).contains(&exponent) {
        let (head, tail) = digits.split_at(1);
        let body = if tail.is_empty() {
            head.to_string()
        } else {
            format!("{head}.{tail}")
        };
        let exp_sign = if exponent < 0 { '-' } else { '+' };
        return format!("{sign}{body}e{exp_sign}{:02}", exponent.abs());
    }
    let point = exponent + 1;
    let body = if point <= 0 {
        let zeros = "0".repeat(usize::try_from(-point).unwrap_or(0));
        format!("0.{zeros}{digits}")
    } else {
        let point = usize::try_from(point).unwrap_or(0);
        if digits.len() <= point {
            format!("{digits}{}.0", "0".repeat(point - digits.len()))
        } else {
            format!("{}.{}", &digits[..point], &digits[point..])
        }
    };
    format!("{sign}{body}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_are_written_as_python_writes_them() {
        for (value, written) in [
            (0.5, "0.5"),
            (1.0, "1.0"),
            (100.0, "100.0"),
            (1e-5, "1e-05"),
            (0.0001, "0.0001"),
            (1e16, "1e+16"),
            (123_456_789_012_345.6, "123456789012345.6"),
            (-2.5, "-2.5"),
            (0.1 + 0.2, "0.30000000000000004"),
            (1.5e300, "1.5e+300"),
        ] {
            assert_eq!(python_float_repr(value), written);
        }
    }

    #[test]
    fn a_stored_boolean_is_one_of_the_words() {
        assert_eq!(
            coerce(ConstantKind::Bool, "x", Some(" Yes ")),
            Ok(Some(Value::Bool(true)))
        );
        assert_eq!(coerce(ConstantKind::Bool, "x", Some("")), Ok(None));
        assert_eq!(
            coerce(ConstantKind::Bool, "x", Some("maybe")),
            Err("x: 'maybe' is not a boolean".to_string())
        );
    }
}
