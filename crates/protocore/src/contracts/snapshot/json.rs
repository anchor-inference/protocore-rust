// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The chain on `serde_json::Value` payloads: what a Rust host reads a
//! stored snapshot as.
//!
//! A JSON value stands for what `json.loads` gives the reference: an
//! object is a `dict` (key order kept: the workspace's `serde_json` has
//! `preserve_order`), an array a `list`, a string a `str`, a number an
//! `int` or a `float`, `true`/`false` a `bool`, `null` `None`. Equality is
//! Python's on those values (`1 == 1.0 == True`). The payload is taken by
//! value, so the caller's copy is left alone by construction and a step
//! moves what it keeps instead of copying it.

use std::borrow::Cow;

use serde_json::{Map, Number, Value};

use super::payload::{Payload, SchemaVersion, Shape, VersionNumber};
use super::pyrepr::{number_repr, py_str};
use super::upcasters::{BuiltinUpcaster, UpcasterRegistry, read_schema_version};
use super::{SnapshotError, SnapshotSchemaError};

/// A JSON payload value (a newtype, so the chain's operations do not land
/// on `serde_json::Value` itself).
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct JsonPayload(pub Value);

fn type_name(value: &Value) -> &'static str {
    match value {
        Value::Null => "NoneType",
        Value::Bool(_) => "bool",
        Value::Number(number) if number.is_f64() => "float",
        Value::Number(_) => "int",
        Value::String(_) => "str",
        Value::Array(_) => "list",
        Value::Object(_) => "dict",
    }
}

/// A Python number of a JSON value: `bool` is an `int`.
enum PyNumber {
    Int(i128),
    Float(f64),
}

fn as_number(value: &Value) -> Option<PyNumber> {
    match value {
        Value::Bool(flag) => Some(PyNumber::Int(i128::from(*flag))),
        Value::Number(number) => Some(number_value(number)),
        _ => None,
    }
}

fn number_value(number: &Number) -> PyNumber {
    if let Some(value) = number.as_i64() {
        PyNumber::Int(i128::from(value))
    } else if let Some(value) = number.as_u64() {
        PyNumber::Int(i128::from(value))
    } else {
        PyNumber::Float(number.as_f64().unwrap_or_default())
    }
}

/// `int == float` as Python compares them: exactly.
fn int_eq_float(int: i128, float: f64) -> bool {
    if float.fract() != 0.0 || !float.is_finite() {
        return false;
    }
    // Every integral f64 within i128 converts exactly; one past the range
    // equals no i128.
    let bound = 2f64.powi(127);
    if float >= bound || float < -bound {
        return false;
    }
    #[allow(clippy::cast_possible_truncation)]
    let whole = float as i128;
    whole == int
}

/// `a == b` of the values `json.loads` gives.
fn py_eq(a: &Value, b: &Value) -> bool {
    crate::exec::stack::deep(|| {
        if let (Some(x), Some(y)) = (as_number(a), as_number(b)) {
            return match (x, y) {
                (PyNumber::Int(x), PyNumber::Int(y)) => x == y,
                (PyNumber::Float(x), PyNumber::Float(y)) => x == y,
                (PyNumber::Int(x), PyNumber::Float(y)) | (PyNumber::Float(y), PyNumber::Int(x)) => {
                    int_eq_float(x, y)
                }
            };
        }
        match (a, b) {
            (Value::Null, Value::Null) => true,
            (Value::String(x), Value::String(y)) => x == y,
            (Value::Array(x), Value::Array(y)) => {
                x.len() == y.len() && x.iter().zip(y).all(|(x, y)| py_eq(x, y))
            }
            (Value::Object(x), Value::Object(y)) => {
                x.len() == y.len()
                    && x.iter()
                        .all(|(key, x)| y.get(key).is_some_and(|y| py_eq(x, y)))
            }
            _ => false,
        }
    })
}

fn truthy(value: &Value) -> bool {
    crate::exec::stack::deep(|| match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => match number_value(number) {
            PyNumber::Int(value) => value != 0,
            PyNumber::Float(value) => value != 0.0,
        },
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(entries) => !entries.is_empty(),
    })
}

impl JsonPayload {
    fn object(&self) -> &Map<String, Value> {
        match &self.0 {
            Value::Object(entries) => entries,
            _ => unreachable!("the chain reads a mapping only after checking its shape"),
        }
    }

    fn object_mut(&mut self) -> Result<&mut Map<String, Value>, SnapshotError> {
        let name = type_name(&self.0);
        match &mut self.0 {
            Value::Object(entries) => Ok(entries),
            _ => Err(SnapshotError::NotAssignable {
                type_name: name.to_owned(),
            }),
        }
    }

    fn into_object(self) -> Map<String, Value> {
        match self.0 {
            Value::Object(entries) => entries,
            _ => unreachable!("the chain reads a mapping only after checking its shape"),
        }
    }
}

impl Payload for JsonPayload {
    type Cx = ();
    type Error = SnapshotError;

    fn cx(&self) {}

    fn none((): ()) -> Self {
        Self(Value::Null)
    }

    fn int((): (), value: i64) -> Self {
        Self(Value::from(value))
    }

    fn text((): (), value: &str) -> Self {
        Self(Value::from(value))
    }

    fn list((): (), items: Vec<Self>) -> Result<Self, SnapshotError> {
        Ok(Self(Value::Array(
            items.into_iter().map(|item| item.0).collect(),
        )))
    }

    fn map((): (), entries: Vec<(&'static str, Self)>) -> Result<Self, SnapshotError> {
        Ok(Self(Value::Object(
            entries
                .into_iter()
                .map(|(key, value)| (key.to_owned(), value.0))
                .collect(),
        )))
    }

    fn shape(&self) -> Shape {
        match &self.0 {
            Value::Object(_) => Shape::Map,
            Value::Array(_) => Shape::List,
            Value::String(_) => Shape::Text,
            _ => Shape::Other,
        }
    }

    fn type_name(&self) -> Result<String, SnapshotError> {
        Ok(type_name(&self.0).to_owned())
    }

    fn display(&self) -> Result<String, SnapshotError> {
        match &self.0 {
            Value::Number(number) => Ok(number_repr(number)),
            other => py_str(other).map_err(|why| SnapshotError::Unrenderable(why.0)),
        }
    }

    fn schema_version(&self) -> Result<SchemaVersion, SnapshotError> {
        Ok(match &self.0 {
            Value::Number(number) if !number.is_f64() => match number.as_i64() {
                Some(value) => SchemaVersion::Int(VersionNumber::Small(value)),
                None => SchemaVersion::Int(VersionNumber::Big { negative: false }),
            },
            _ => SchemaVersion::NotInt,
        })
    }

    fn eq_text(&self, text: &str) -> Result<bool, SnapshotError> {
        Ok(matches!(&self.0, Value::String(value) if value == text))
    }

    fn ne_text(&self, text: &str) -> Result<bool, SnapshotError> {
        Ok(!self.eq_text(text)?)
    }

    fn eq_value(&self, other: &Self) -> Result<bool, SnapshotError> {
        Ok(py_eq(&self.0, &other.0))
    }

    fn truthy(&self) -> Result<bool, SnapshotError> {
        Ok(truthy(&self.0))
    }

    fn to_text(&self) -> Result<Self, SnapshotError> {
        py_str(&self.0)
            .map(|text| Self(Value::String(text)))
            .map_err(|why| SnapshotError::Unrenderable(why.0))
    }

    fn utf8(&self) -> Result<Option<Cow<'_, str>>, SnapshotError> {
        Ok(match &self.0 {
            Value::String(text) => Some(Cow::Borrowed(text.as_str())),
            _ => None,
        })
    }

    fn items(&self) -> Result<Option<Vec<Self>>, SnapshotError> {
        Ok(match &self.0 {
            Value::Array(items) => Some(items.iter().cloned().map(Self).collect()),
            _ => None,
        })
    }

    fn get(&self, key: &str) -> Result<Self, SnapshotError> {
        Ok(Self(self.object().get(key).cloned().unwrap_or(Value::Null)))
    }

    fn contains(&self, key: &str) -> Result<bool, SnapshotError> {
        Ok(self.object().contains_key(key))
    }

    fn copy_map(self) -> Result<Self, SnapshotError> {
        Ok(self)
    }

    fn without(self, keys: &[&str]) -> Result<Self, SnapshotError> {
        let mut entries = self.into_object();
        entries.retain(|key, _| !keys.contains(&key.as_str()));
        Ok(Self(Value::Object(entries)))
    }

    fn with_defaults(self, defaults: Vec<(&'static str, Self)>) -> Result<Self, SnapshotError> {
        let entries = self.into_object();
        let mut out = Map::with_capacity(defaults.len() + entries.len());
        for (key, value) in defaults {
            out.insert(key.to_owned(), value.0);
        }
        // `insert` on a present key replaces the value in place: the
        // default's position, the payload's value, as `{**d, **x}` gives.
        for (key, value) in entries {
            out.insert(key, value);
        }
        Ok(Self(Value::Object(out)))
    }

    fn set(&mut self, key: &str, value: Self) -> Result<(), SnapshotError> {
        self.object_mut()?.insert(key.to_owned(), value.0);
        Ok(())
    }

    fn set_default(&mut self, key: &str, value: Self) -> Result<(), SnapshotError> {
        self.object_mut()?.entry(key.to_owned()).or_insert(value.0);
        Ok(())
    }

    fn map_list_field(
        self,
        key: &str,
        _copy_otherwise: bool,
        f: &mut dyn FnMut(Self) -> Result<Self, SnapshotError>,
    ) -> Result<Self, SnapshotError> {
        let mut entries = self.into_object();
        if let Some(Value::Array(items)) = entries.get_mut(key) {
            let taken = std::mem::take(items);
            let mut lifted = Vec::with_capacity(taken.len());
            for item in taken {
                lifted.push(f(Self(item))?.0);
            }
            *items = lifted;
        }
        Ok(Self(Value::Object(entries)))
    }

    fn update_map_field(
        &mut self,
        key: &str,
        f: &mut dyn FnMut(&mut Self) -> Result<(), SnapshotError>,
    ) -> Result<(), SnapshotError> {
        let entries = self.object_mut()?;
        if let Some(slot) = entries.get_mut(key)
            && slot.is_object()
        {
            let mut inner = Self(std::mem::take(slot));
            let outcome = f(&mut inner);
            *slot = inner.0;
            outcome?;
        }
        Ok(())
    }
}

/// `migrate_snapshot(snapshot)`: refuse a snapshot this build cannot read;
/// return the rest at the current version.
pub fn migrate_snapshot(snapshot: Value) -> Result<Value, SnapshotError> {
    builtin_registry()
        .upgrade(JsonPayload(snapshot))
        .map(|payload| payload.0)
}

/// `read_schema_version(snapshot)` of a JSON payload.
pub fn read_json_schema_version(snapshot: &Value) -> Result<i64, SnapshotError> {
    let payload = JsonPayload(snapshot.clone());
    match read_schema_version(&payload)?.number {
        VersionNumber::Small(value) => Ok(value),
        // A JSON integer past i64 is a u64, past every version.
        VersionNumber::Big { .. } => Err(SnapshotSchemaError::new(format!(
            "snapshot schema version {} was written by a newer build; this one reads at most {}",
            payload.get(super::SNAPSHOT_SCHEMA_KEY)?.display()?,
            super::SNAPSHOT_SCHEMA_VERSION
        ))
        .into()),
    }
}

fn builtin_registry() -> &'static UpcasterRegistry<BuiltinUpcaster> {
    static REGISTRY: std::sync::LazyLock<UpcasterRegistry<BuiltinUpcaster>> =
        std::sync::LazyLock::new(UpcasterRegistry::builtin);
    &REGISTRY
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn python_equality_on_json_values() {
        assert!(py_eq(&json!(1), &json!(1.0)));
        assert!(py_eq(&json!(true), &json!(1)));
        assert!(!py_eq(&json!("1"), &json!(1)));
        assert!(py_eq(&json!({"a": 1, "b": 2}), &json!({"b": 2, "a": 1.0})));
        assert!(!py_eq(&json!(null), &json!(false)));
    }

    #[test]
    fn a_versionless_payload_keeps_the_reference_key_order() {
        let migrated = migrate_snapshot(json!({"run_id": "r", "turn_count": 7})).unwrap();
        let keys: Vec<&str> = migrated
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(
            keys,
            [
                "last_request_manifest",
                "compact_checkpoint",
                "active_rule_paths",
                "discovered_rules",
                "session_grants",
                "profile_audit",
                "spans",
                "skill_catalog_block_sha256",
                "run_id",
                "turn_count",
                "schema_version",
                "run_scoped_state",
                "pending_interrupts",
                "discovered_tools",
                "deferred_tool_groups",
                "tool_group_rules_given",
                "tool_group_rules_mark",
                "run_cause",
                "last_step_settings",
            ]
        );
    }
}
