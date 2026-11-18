// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! What the upcaster chain reads of a payload value and how it builds one.
//!
//! Every operation is one Python expression of the reference's
//! `contracts/snapshot.py`, with its semantics: `get` is `dict.get` (absent
//! reads as `None`), equality is Python's `==` with the payload value on the
//! left, the copies are `dict(x)` and `{**x, ...}` (the result's key order
//! is the reference's), `str` is Python's `str()`. A value's kind is the
//! reference's `isinstance` test: [`Shape::Map`] is a `dict`, [`Shape::List`]
//! a `list`, [`Shape::Text`] a `str`.

use std::borrow::Cow;

use super::{SnapshotSchemaError, UpcasterInputError};

/// The `isinstance` class of a payload value the chain tells apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Shape {
    /// `isinstance(x, dict)`.
    Map,
    /// `isinstance(x, list)`.
    List,
    /// `isinstance(x, str)`.
    Text,
    /// Anything else.
    Other,
}

/// The integer a version field holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum VersionNumber {
    /// An integer the crate holds.
    Small(i64),
    /// An integer past `i64` (a Python `int` has no bound); `negative` gives
    /// its side.
    Big {
        /// Below zero.
        negative: bool,
    },
}

/// What `snapshot[SNAPSHOT_SCHEMA_KEY]` is, for `read_schema_version`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum SchemaVersion {
    /// `isinstance(v, int) and not isinstance(v, bool)`.
    Int(VersionNumber),
    /// Anything else, `bool` included.
    NotInt,
}

/// A value of a snapshot payload, as the upcaster chain sees it.
///
/// Methods on a mapping (`get`, `contains`, `copy_map`, ...) are called on
/// values whose [`Payload::shape`] is [`Shape::Map`] only; the chain checks
/// before it calls.
pub trait Payload: Sized {
    /// What building a value needs (nothing for JSON; the interpreter for
    /// Python objects).
    type Cx: Copy;
    /// The error of an operation; a refusal of the schema and a step handed
    /// a non-mapping convert into it.
    type Error: From<SnapshotSchemaError> + From<UpcasterInputError>;

    /// The context values are built in.
    fn cx(&self) -> Self::Cx;

    /// `None`.
    fn none(cx: Self::Cx) -> Self;
    /// An `int`.
    fn int(cx: Self::Cx, value: i64) -> Self;
    /// A `str`.
    fn text(cx: Self::Cx, value: &str) -> Self;
    /// A new `list` of `items`.
    fn list(cx: Self::Cx, items: Vec<Self>) -> Result<Self, Self::Error>;
    /// A new `dict` of `entries`, in order.
    fn map(cx: Self::Cx, entries: Vec<(&'static str, Self)>) -> Result<Self, Self::Error>;

    /// The value's `isinstance` class.
    fn shape(&self) -> Shape;
    /// `type(x).__name__`.
    fn type_name(&self) -> Result<String, Self::Error>;
    /// `f"{x}"`, for the messages that print the value.
    fn display(&self) -> Result<String, Self::Error>;
    /// The value as a schema version.
    fn schema_version(&self) -> Result<SchemaVersion, Self::Error>;
    /// `x == text`.
    fn eq_text(&self, text: &str) -> Result<bool, Self::Error>;
    /// `x != text`.
    fn ne_text(&self, text: &str) -> Result<bool, Self::Error>;
    /// `x == other`.
    fn eq_value(&self, other: &Self) -> Result<bool, Self::Error>;
    /// `bool(x)`.
    fn truthy(&self) -> Result<bool, Self::Error>;
    /// `str(x)`.
    fn to_text(&self) -> Result<Self, Self::Error>;
    /// For a `str`: its UTF-8 bytes (`x.encode()`, which fails as Python's
    /// does on text UTF-8 cannot carry); `None` for anything else.
    fn utf8(&self) -> Result<Option<Cow<'_, str>>, Self::Error>;
    /// For a `list`: its items, in order; `None` for anything else.
    fn items(&self) -> Result<Option<Vec<Self>>, Self::Error>;

    /// `x.get(key)` of a mapping: the value, or `None` when absent.
    fn get(&self, key: &str) -> Result<Self, Self::Error>;
    /// `key in x` of a mapping.
    fn contains(&self, key: &str) -> Result<bool, Self::Error>;
    /// `dict(x)` of a mapping: a new mapping of the same entries in order.
    /// An owned value may be moved rather than copied.
    fn copy_map(self) -> Result<Self, Self::Error>;
    /// `{k: v for k, v in x.items() if k not in keys}`.
    fn without(self, keys: &[&str]) -> Result<Self, Self::Error>;
    /// `{**defaults, **x}`: the defaults first, in order, each replaced in
    /// place by `x`'s value when `x` has the key, then `x`'s other keys.
    fn with_defaults(self, defaults: Vec<(&'static str, Self)>) -> Result<Self, Self::Error>;
    /// `x[key] = value` (on whatever the value is: a step of a host's
    /// registry may return anything).
    fn set(&mut self, key: &str, value: Self) -> Result<(), Self::Error>;
    /// `x.setdefault(key, value)` of a mapping.
    fn set_default(&mut self, key: &str, value: Self) -> Result<(), Self::Error>;
    /// `{**x, key: [f(item) for item in x[key]]}` when `x.get(key)` is a
    /// list. Otherwise `dict(x)` when `copy_otherwise`, else `x` itself.
    fn map_list_field(
        self,
        key: &str,
        copy_otherwise: bool,
        f: &mut dyn FnMut(Self) -> Result<Self, Self::Error>,
    ) -> Result<Self, Self::Error>;
    /// `x[key] = f(dict(x[key]))` when `x.get(key)` is a mapping; nothing
    /// otherwise.
    fn update_map_field(
        &mut self,
        key: &str,
        f: &mut dyn FnMut(&mut Self) -> Result<(), Self::Error>,
    ) -> Result<(), Self::Error>;
}
