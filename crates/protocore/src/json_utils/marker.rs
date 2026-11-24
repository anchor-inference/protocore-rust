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
//! one it was: a process that never meets such an integer pays one atomic
//! read per conversion.

use std::sync::LazyLock;
use std::sync::atomic::{AtomicBool, Ordering};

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
}
