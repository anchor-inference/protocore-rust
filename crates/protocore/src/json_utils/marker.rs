// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! An integer a `serde_json::Value` cannot hold, in a document.
//!
//! A host's `dict[str, Any]` field holds a Python integer of any size, and the
//! documents of the crate are `serde_json::Value`s, whose numbers stop at 64
//! bits. An integer past them stands in a document as an object of one key,
//! [`key`], whose text is the integer in hex (`"-1f..."`), and every
//! conversion of a document out of the crate - to host objects, to JSON text,
//! to the text a digest or a token count is made of - writes the integer
//! again ([`int_of`]).
//!
//! The key is the one a data object cannot carry: it holds a random number
//! made when the process first asks for it, so no host dictionary, no tool
//! argument a model wrote, no JSON read from a store has it (a marker is made
//! only by [`stand_in`], and never written as text: a document written out
//! carries the integer). A reader accepts an object only when its one key is
//! [`key`] and its text is a hex number, so even an object that somehow
//! carried the key is a dictionary unless it is exactly a marker.
//!
//! The first marker made sets [`seen`], and until then each conversion is the
//! one it was: a process that never meets such an integer pays one relaxed
//! atomic read per conversion, and a writer of text one UTF-8 check of what it
//! wrote (`String::from_utf8`: `serde_json::to_string` skips it with an
//! `unsafe` this workspace does not take).
//!
//! The flag is the process's and is never cleared: one integer past 64 bits in
//! one session leaves it set for every session of the process. From then on a
//! document in hand ([`Document`]) is written by a walk that looks at each
//! object for a marker, and any other structure written as text (a tool's
//! definition, a request's body) is first made a `serde_json::Value`
//! (`to_value`, a deep copy), then walked. `to_value` refuses an integer of
//! `u128` past 64 bits and gives one value to the repeated keys of a
//! `#[serde(flatten)]`, which a direct writer would write; no type written
//! here holds either today.
//!
//! JSON text is written here and nowhere else: [`to_string`], [`to_vec`],
//! [`to_vec_with`] and [`to_writer`] for anything serde writes,
//! [`document_to_string`] and [`document_to_vec_with`] for a document
//! already in hand. They write a marker as the number it stands for. The
//! workspace denies `serde_json`'s own writers (`clippy.toml`), which would
//! write the marker's key into the text: into a request to a provider, a
//! digest, a stored blob - text a model may read, and then forge an integer
//! with in the arguments of a call.

use std::io;
use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

use serde::ser::{Error as _, SerializeMap, SerializeSeq};
use serde::{Serialize, Serializer};
use serde_json::ser::{CompactFormatter, Formatter};
use serde_json::{Map, Value};

use super::bigint::Int;

static KEY: LazyLock<String> =
    LazyLock::new(|| format!("$protocore.int.{}", uuid::Uuid::new_v4().simple()));

static SEEN: AtomicBool = AtomicBool::new(false);

/// The one key of the object that stands for an integer past 64 bits, in
/// this process.
pub fn key() -> &'static str {
    &KEY
}

/// Whether any document of this process holds such an integer.
#[inline]
pub fn seen() -> bool {
    SEEN.load(Ordering::Relaxed)
}

/// Say that a document now holds one (made elsewhere than by [`stand_in`]).
pub fn note() {
    SEEN.store(true, Ordering::Relaxed);
}

/// Whether `text` is an integer in hex: an optional `-`, then `0-9a-f`.
pub fn is_hex(text: &str) -> bool {
    let digits = text.strip_prefix('-').unwrap_or(text);
    !digits.is_empty()
        && digits
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
}

/// The document's stand-in for the integer written `hex` (`format(n, "x")`).
/// `None` when `hex` is no integer.
pub fn stand_in(hex: &str) -> Option<Value> {
    if !is_hex(hex) {
        return None;
    }
    note();
    let mut map = Map::with_capacity(1);
    map.insert(key().to_owned(), Value::String(hex.to_owned()));
    Some(Value::Object(map))
}

/// The hex text of an object that stands for an integer, or `None`.
pub fn hex_of(map: &Map<String, Value>) -> Option<&str> {
    if map.len() != 1 {
        return None;
    }
    match map.get(key()) {
        Some(Value::String(text)) if is_hex(text) => Some(text),
        _ => None,
    }
}

/// The integer an object stands for, or `None`.
pub fn int_of(map: &Map<String, Value>) -> Option<Int> {
    let text = hex_of(map)?;
    let (negative, digits) = match text.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let values: Vec<u8> = digits
        .bytes()
        .map(|b| {
            if b.is_ascii_digit() {
                b - b'0'
            } else {
                b - b'a' + 10
            }
        })
        .collect();
    Some(Int::from_radix(&values, 16, negative))
}

/// A document `serde_json` writes as text with every marker written as the
/// number it stands for. Only a text serializer of `serde_json` takes it
/// (the number is a raw value).
struct Decoded<'a>(&'a Value);

impl Serialize for Decoded<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        match self.0 {
            Value::Object(map) => DecodedMap(map).serialize(serializer),
            Value::Array(items) => {
                let mut out = serializer.serialize_seq(Some(items.len()))?;
                for item in items {
                    out.serialize_element(&Decoded(item))?;
                }
                out.end()
            }
            other => other.serialize(serializer),
        }
    }
}

struct DecodedMap<'a>(&'a Map<String, Value>);

impl Serialize for DecodedMap<'_> {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        if let Some(int) = int_of(self.0) {
            let sign = if int.is_negative() { "-" } else { "" };
            let raw =
                serde_json::value::RawValue::from_string(format!("{sign}{}", int.decimal_digits()))
                    .map_err(S::Error::custom)?;
            return raw.serialize(serializer);
        }
        let mut out = serializer.serialize_map(Some(self.0.len()))?;
        for (key, value) in self.0 {
            out.serialize_entry(key, &Decoded(value))?;
        }
        out.end()
    }
}

/// A document in hand: a `serde_json::Value` or the map of an object.
pub trait Document: Serialize {
    #[doc(hidden)]
    fn decoded<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error>;
}

impl Document for Value {
    fn decoded<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        Decoded(self).serialize(serializer)
    }
}

impl Document for Map<String, Value> {
    fn decoded<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        DecodedMap(self).serialize(serializer)
    }
}

/// `value` through `serializer`, a marker anywhere in it written as its
/// number. Until a marker is made this is `value.serialize(serializer)`; then
/// `value` is made a document first (what it writes is the same).
fn write<T, S>(value: &T, serializer: S) -> Result<S::Ok, S::Error>
where
    T: Serialize + ?Sized,
    S: Serializer,
{
    if !seen() {
        return value.serialize(serializer);
    }
    let document = serde_json::to_value(value).map_err(S::Error::custom)?;
    Decoded(&document).serialize(serializer)
}

// The two functions below are the only places that make a serializer of
// `serde_json`; every one they make writes through `write` or `decoded`.

#[allow(clippy::disallowed_methods)]
fn write_with<W, F, T>(writer: W, formatter: F, value: &T) -> serde_json::Result<()>
where
    W: io::Write,
    F: Formatter,
    T: Serialize + ?Sized,
{
    // A document is written level by level on the thread's stack, and a debug
    // level is several frames: below `RED_ZONE` the write runs on a heap segment.
    crate::exec::stack::deep(|| {
        let mut serializer = serde_json::Serializer::with_formatter(writer, formatter);
        write(value, &mut serializer)
    })
}

#[allow(clippy::disallowed_methods)]
fn write_document_with<W, F, D>(writer: W, formatter: F, document: &D) -> serde_json::Result<()>
where
    W: io::Write,
    F: Formatter,
    D: Document + ?Sized,
{
    crate::exec::stack::deep(|| {
        let mut serializer = serde_json::Serializer::with_formatter(writer, formatter);
        if seen() {
            document.decoded(&mut serializer)
        } else {
            document.serialize(&mut serializer)
        }
    })
}

/// The text `CompactFormatter` wrote.
fn compact_text(bytes: Vec<u8>) -> String {
    // `CompactFormatter` writes the bytes of `str`s, escapes, ASCII
    // punctuation and digits: UTF-8, so this never takes the lossy branch.
    String::from_utf8(bytes)
        .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
}

/// `serde_json::to_string`, a marker written as its number.
pub fn to_string<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<String> {
    to_vec(value).map(compact_text)
}

/// `serde_json::to_vec`, a marker written as its number.
pub fn to_vec<T: Serialize + ?Sized>(value: &T) -> serde_json::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(128);
    write_with(&mut out, CompactFormatter, value)?;
    Ok(out)
}

/// `value` written with `formatter` (`PrettyFormatter` for an indent), a
/// marker written as its number.
pub fn to_vec_with<T, F>(value: &T, formatter: F) -> serde_json::Result<Vec<u8>>
where
    T: Serialize + ?Sized,
    F: Formatter,
{
    let mut out = Vec::with_capacity(128);
    write_with(&mut out, formatter, value)?;
    Ok(out)
}

/// `serde_json::to_writer`, a marker written as its number.
pub fn to_writer<W: io::Write, T: Serialize + ?Sized>(
    writer: W,
    value: &T,
) -> serde_json::Result<()> {
    write_with(writer, CompactFormatter, value)
}

/// [`to_string`] of a document in hand, without making it again.
pub fn document_to_string<D: Document + ?Sized>(document: &D) -> serde_json::Result<String> {
    document_to_vec_with(document, CompactFormatter).map(compact_text)
}

/// The JSON text of `value`, what `value.to_string()` (its `Display`)
/// writes, with a marker written as its number.
pub fn text(value: &Value) -> String {
    document_to_string(value).unwrap_or_default()
}

/// [`to_vec`] of a document in hand, without making it again.
pub fn document_to_vec<D: Document + ?Sized>(document: &D) -> serde_json::Result<Vec<u8>> {
    document_to_vec_with(document, CompactFormatter)
}

/// [`to_vec_with`] of a document in hand, without making it again.
pub fn document_to_vec_with<D, F>(document: &D, formatter: F) -> serde_json::Result<Vec<u8>>
where
    D: Document + ?Sized,
    F: Formatter,
{
    let mut out = Vec::with_capacity(128);
    write_document_with(&mut out, formatter, document)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_marker_is_read_back_as_the_integer() {
        let stood = stand_in("-3e8").unwrap();
        let Value::Object(map) = &stood else { panic!() };
        assert_eq!(int_of(map).unwrap().to_string(), "-1000");
        assert!(seen());
    }

    #[test]
    fn an_object_of_the_data_is_never_a_marker() {
        for text in ["12", "x", "[1,2]", "0x12", "", "-", "-0x1"] {
            let mut map = Map::new();
            map.insert("$protocore.int".to_owned(), Value::String(text.to_owned()));
            assert!(hex_of(&map).is_none(), "{text}");
        }
        let mut map = Map::new();
        map.insert(key().to_owned(), Value::String("zz".to_owned()));
        assert!(hex_of(&map).is_none());
        map.insert("other".to_owned(), Value::Null);
        assert!(hex_of(&map).is_none());
    }

    #[test]
    fn the_key_is_this_process_s_own_and_not_a_name_a_caller_can_guess() {
        assert!(key().starts_with("$protocore.int."));
        assert_eq!(key().len(), "$protocore.int.".len() + 32);
    }

    #[test]
    fn a_serde_value_with_a_marker_is_the_integer_to_the_serializers() {
        let mut outer = Map::new();
        outer.insert("n".to_owned(), stand_in("400000000000000000").unwrap());
        outer.insert("k".to_owned(), Value::from(1));
        let text = crate::json_utils::dumps_serde(
            &Value::Object(outer),
            crate::json_utils::DumpOptions::default(),
        );
        assert_eq!(text, r#"{"n": 1180591620717411303424, "k": 1}"#);
    }

    #[derive(serde::Serialize)]
    struct Holder {
        name: &'static str,
        body: Value,
    }

    fn wide() -> Value {
        let mut inner = Map::new();
        inner.insert(
            "maximum".to_owned(),
            stand_in("400000000000000000").unwrap(),
        );
        inner.insert(
            "list".to_owned(),
            Value::Array(vec![stand_in("-ff").unwrap(), Value::from(2)]),
        );
        Value::Object(inner)
    }

    #[test]
    fn every_writer_writes_the_number_and_never_the_key() {
        let holder = Holder {
            name: "t",
            body: wide(),
        };
        let expected = r#"{"maximum":1180591620717411303424,"list":[-255,2]}"#;
        let texts = [
            to_string(&holder).unwrap(),
            String::from_utf8(to_vec(&holder).unwrap()).unwrap(),
            {
                let mut out = Vec::new();
                to_writer(&mut out, &holder).unwrap();
                String::from_utf8(out).unwrap()
            },
        ];
        for text in &texts {
            assert_eq!(text, &format!(r#"{{"name":"t","body":{expected}}}"#));
        }
        assert_eq!(document_to_string(&holder.body).unwrap(), expected);
        assert_eq!(text(&holder.body), expected);
        let Value::Object(map) = &holder.body else {
            panic!()
        };
        assert_eq!(
            String::from_utf8(document_to_vec(map).unwrap()).unwrap(),
            expected
        );
        let pretty = document_to_vec_with(
            &holder.body,
            serde_json::ser::PrettyFormatter::with_indent(b"  "),
        )
        .unwrap();
        let pretty = String::from_utf8(pretty).unwrap();
        assert!(
            pretty.contains("\"maximum\": 1180591620717411303424"),
            "{pretty}"
        );
        let indented =
            to_vec_with(&holder, serde_json::ser::PrettyFormatter::with_indent(b" ")).unwrap();
        assert!(String::from_utf8(indented).unwrap().contains("-255"));
        for text in texts.iter().chain([&pretty]) {
            assert!(!text.contains(key()), "{text}");
        }
    }

    #[test]
    fn a_document_without_a_marker_is_written_as_serde_json_writes_it() {
        let document =
            serde_json::json!({"a": [1, 2.5, "é\u{1}"], "b": {"c": null}, "$protocore.int": "ff"});
        // `Display` is serde_json's own compact writer.
        let plain = document.to_string();
        assert_eq!(document_to_string(&document).unwrap(), plain);
        assert_eq!(to_string(&document).unwrap(), plain);
        assert_eq!(text(&document), plain);
    }
}
