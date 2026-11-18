// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Text as Python holds it: a sequence of code points, lone surrogates
//! included.
//!
//! A model that cuts an emoji's surrogate pair at a chunk boundary leaves
//! `"\ud83d"` in its output, and `json.loads` keeps that lone surrogate in
//! the string it returns. UTF-8 cannot hold it, so [`PyStr`] stores text in
//! the encoding Python's `surrogatepass` error handler writes: UTF-8 in which
//! a surrogate code point is encoded on its own like any other three-byte
//! character. Text without surrogates is plain UTF-8 and reads back as a
//! `&str` at no cost.
//!
//! Every structural character the parsers look for is ASCII, and no byte of a
//! multi-byte sequence is below `0x80`, so a scan over the bytes sees the
//! same structure as a scan over the code points; positions reported to a
//! Python caller are converted to code point indices.

use std::borrow::Cow;
use std::fmt;

/// The code points of `str.isspace()`, which are also what `\s` matches in
/// a `str` pattern and what `str.strip()` removes.
pub const PY_WHITESPACE: [u32; 29] = [
    0x09, 0x0A, 0x0B, 0x0C, 0x0D, 0x1C, 0x1D, 0x1E, 0x1F, 0x20, 0x85, 0xA0, 0x1680, 0x2000, 0x2001,
    0x2002, 0x2003, 0x2004, 0x2005, 0x2006, 0x2007, 0x2008, 0x2009, 0x200A, 0x2028, 0x2029, 0x202F,
    0x205F, 0x3000,
];

/// The last code point.
const MAX_CODE_POINT: u32 = 0x10_FFFF;
const SURROGATE_FIRST: u32 = 0xD800;
const SURROGATE_LAST: u32 = 0xDFFF;

/// Whether `cp` is a space by `str.isspace()`.
pub fn is_py_space(cp: u32) -> bool {
    PY_WHITESPACE.binary_search(&cp).is_ok()
}

/// Whether `cp` is a surrogate code point.
pub const fn is_surrogate(cp: u32) -> bool {
    cp >= SURROGATE_FIRST && cp <= SURROGATE_LAST
}

/// Length of the sequence a lead byte starts.
const fn sequence_len(lead: u8) -> usize {
    if lead < 0x80 {
        1
    } else if lead < 0xE0 {
        2
    } else if lead < 0xF0 {
        3
    } else {
        4
    }
}

/// The code point at byte `index` of generalised UTF-8 `bytes`, and its
/// length in bytes. `index` must be the start of a sequence.
pub fn decode_at(bytes: &[u8], index: usize) -> (u32, usize) {
    let lead = bytes[index];
    let len = sequence_len(lead).min(bytes.len() - index);
    let cp = match len {
        1 => u32::from(lead),
        2 => (u32::from(lead & 0x1F) << 6) | u32::from(bytes[index + 1] & 0x3F),
        3 => {
            (u32::from(lead & 0x0F) << 12)
                | (u32::from(bytes[index + 1] & 0x3F) << 6)
                | u32::from(bytes[index + 2] & 0x3F)
        }
        _ => {
            (u32::from(lead & 0x07) << 18)
                | (u32::from(bytes[index + 1] & 0x3F) << 12)
                | (u32::from(bytes[index + 2] & 0x3F) << 6)
                | u32::from(bytes[index + 3] & 0x3F)
        }
    };
    (cp, len)
}

/// The code point that ends at byte `end` (exclusive), and its length.
pub fn decode_before(bytes: &[u8], end: usize) -> (u32, usize) {
    let mut start = end - 1;
    while start > 0 && bytes[start] & 0xC0 == 0x80 {
        start -= 1;
    }
    let (cp, _) = decode_at(bytes, start);
    (cp, end - start)
}

/// Number of code points in generalised UTF-8 `bytes`.
pub fn count_chars(bytes: &[u8]) -> usize {
    bytes.iter().filter(|byte| **byte & 0xC0 != 0x80).count()
}

/// Whether at least `n` code points start at byte `from`.
pub fn has_chars(bytes: &[u8], from: usize, n: usize) -> bool {
    let mut index = from;
    for _ in 0..n {
        if index >= bytes.len() {
            return false;
        }
        index += sequence_len(bytes[index]);
    }
    true
}

/// Append code point `cp` to `out` in generalised UTF-8.
pub fn push_code_point(out: &mut Vec<u8>, cp: u32) {
    // The casts keep the low bits of each six-bit group, which is the point.
    #[allow(clippy::cast_possible_truncation)]
    match cp {
        0..=0x7F => out.push(cp as u8),
        0x80..=0x7FF => {
            out.push(0xC0 | (cp >> 6) as u8);
            out.push(0x80 | (cp & 0x3F) as u8);
        }
        0x800..=0xFFFF => {
            out.push(0xE0 | (cp >> 12) as u8);
            out.push(0x80 | ((cp >> 6) & 0x3F) as u8);
            out.push(0x80 | (cp & 0x3F) as u8);
        }
        _ => {
            out.push(0xF0 | (cp >> 18) as u8);
            out.push(0x80 | ((cp >> 12) & 0x3F) as u8);
            out.push(0x80 | ((cp >> 6) & 0x3F) as u8);
            out.push(0x80 | (cp & 0x3F) as u8);
        }
    }
}

/// `text.strip()`: the bytes of `text` without leading and trailing
/// `str.isspace()` code points.
pub fn py_strip(text: &[u8]) -> &[u8] {
    py_rstrip(py_lstrip(text))
}

/// `text.lstrip()`.
pub fn py_lstrip(text: &[u8]) -> &[u8] {
    let mut start = 0;
    while start < text.len() {
        let (cp, len) = decode_at(text, start);
        if !is_py_space(cp) {
            break;
        }
        start += len;
    }
    &text[start..]
}

/// `text.rstrip()`.
pub fn py_rstrip(text: &[u8]) -> &[u8] {
    let mut end = text.len();
    while end > 0 {
        let (cp, len) = decode_before(text, end);
        if !is_py_space(cp) {
            break;
        }
        end -= len;
    }
    &text[..end]
}

/// Code points of generalised UTF-8 bytes, with their byte offsets.
#[derive(Clone)]
pub struct CodePoints<'a> {
    bytes: &'a [u8],
    index: usize,
}

impl<'a> CodePoints<'a> {
    /// The code points of `bytes`.
    pub fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, index: 0 }
    }
}

impl Iterator for CodePoints<'_> {
    /// `(byte offset, code point)`.
    type Item = (usize, u32);

    fn next(&mut self) -> Option<Self::Item> {
        if self.index >= self.bytes.len() {
            return None;
        }
        let start = self.index;
        let (cp, len) = decode_at(self.bytes, start);
        self.index += len;
        Some((start, cp))
    }
}

/// A Python `str`: code points, lone surrogates included, stored as
/// generalised UTF-8 (see the module documentation).
#[derive(Clone, Default, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct PyStr {
    bytes: Vec<u8>,
}

impl PyStr {
    /// The empty string.
    pub const fn new() -> Self {
        Self { bytes: Vec::new() }
    }

    /// The text of generalised UTF-8 bytes, or the bytes back when they are
    /// not well formed (a truncated sequence, an overlong form, a code point
    /// past U+10FFFF).
    pub fn from_generalized_utf8(bytes: Vec<u8>) -> Result<Self, Vec<u8>> {
        let mut index = 0;
        while index < bytes.len() {
            let lead = bytes[index];
            let len = match lead {
                0x00..=0x7F => 1,
                0xC2..=0xDF => 2,
                0xE0..=0xEF => 3,
                0xF0..=0xF4 => 4,
                _ => return Err(bytes),
            };
            if index + len > bytes.len()
                || bytes[index + 1..index + len]
                    .iter()
                    .any(|byte| byte & 0xC0 != 0x80)
            {
                return Err(bytes);
            }
            let (cp, _) = decode_at(&bytes, index);
            let shortest = match cp {
                0..=0x7F => 1,
                0x80..=0x7FF => 2,
                0x800..=0xFFFF => 3,
                _ => 4,
            };
            if shortest != len || cp > MAX_CODE_POINT {
                return Err(bytes);
            }
            index += len;
        }
        Ok(Self { bytes })
    }

    /// The text of code points; `None` when one is past U+10FFFF.
    pub fn from_code_points(points: impl IntoIterator<Item = u32>) -> Option<Self> {
        let mut out = Self::new();
        for cp in points {
            if cp > MAX_CODE_POINT {
                return None;
            }
            out.push(cp);
        }
        Some(out)
    }

    /// Wrap bytes known to be generalised UTF-8 (a slice of a [`PyStr`] cut
    /// at sequence boundaries).
    pub(crate) fn from_bytes_unchecked(bytes: Vec<u8>) -> Self {
        Self { bytes }
    }

    pub(crate) fn from_slice(bytes: &[u8]) -> Self {
        Self {
            bytes: bytes.to_vec(),
        }
    }

    /// The string's bytes (generalised UTF-8).
    pub fn as_bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The string's bytes, taking it apart.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }

    /// The text as UTF-8, when it holds no surrogate.
    pub fn as_str(&self) -> Option<&str> {
        std::str::from_utf8(&self.bytes).ok()
    }

    /// The text with every surrogate replaced by U+FFFD.
    pub fn to_string_lossy(&self) -> Cow<'_, str> {
        match self.as_str() {
            Some(text) => Cow::Borrowed(text),
            None => Cow::Owned(
                self.code_points()
                    .map(|cp| char::from_u32(cp).unwrap_or(char::REPLACEMENT_CHARACTER))
                    .collect(),
            ),
        }
    }

    /// Whether the text holds a surrogate code point.
    pub fn has_surrogates(&self) -> bool {
        self.as_str().is_none()
    }

    /// Whether the string is empty.
    pub fn is_empty(&self) -> bool {
        self.bytes.is_empty()
    }

    /// `len(text)`: the number of code points.
    pub fn len_chars(&self) -> usize {
        count_chars(&self.bytes)
    }

    /// Length in bytes of the stored form.
    pub fn len_bytes(&self) -> usize {
        self.bytes.len()
    }

    /// The string's code points, in order.
    pub fn code_points(&self) -> impl Iterator<Item = u32> + '_ {
        CodePoints::new(&self.bytes).map(|(_, cp)| cp)
    }

    /// Append one code point (any, surrogates included).
    pub fn push(&mut self, cp: u32) {
        push_code_point(&mut self.bytes, cp);
    }

    /// Append `text`.
    pub fn push_str(&mut self, text: &str) {
        self.bytes.extend_from_slice(text.as_bytes());
    }

    /// Append another Python string.
    pub fn push_pystr(&mut self, text: &Self) {
        self.bytes.extend_from_slice(&text.bytes);
    }

    /// Empty the string.
    pub fn clear(&mut self) {
        self.bytes.clear();
    }

    /// `text.strip()`.
    pub fn strip(&self) -> Self {
        Self::from_slice(py_strip(&self.bytes))
    }

    /// The last `n` code points.
    pub fn last_chars(&self, n: usize) -> Self {
        let mut start = self.bytes.len();
        let mut taken = 0;
        while start > 0 && taken < n {
            let (_, len) = decode_before(&self.bytes, start);
            start -= len;
            taken += 1;
        }
        Self::from_slice(&self.bytes[start..])
    }
}

impl From<&str> for PyStr {
    fn from(text: &str) -> Self {
        Self {
            bytes: text.as_bytes().to_vec(),
        }
    }
}

impl From<String> for PyStr {
    fn from(text: String) -> Self {
        Self {
            bytes: text.into_bytes(),
        }
    }
}

impl fmt::Debug for PyStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.to_string_lossy(), f)
    }
}

impl fmt::Display for PyStr {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_string_lossy())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn whitespace_table_is_sorted_for_the_search() {
        assert!(PY_WHITESPACE.windows(2).all(|pair| pair[0] < pair[1]));
        assert!(is_py_space(0x1C) && is_py_space(0x3000) && !is_py_space(0x200B));
    }

    #[test]
    fn a_lone_surrogate_round_trips() {
        let mut text = PyStr::from("a");
        text.push(0xD83D);
        text.push(u32::from('b'));
        assert_eq!(text.len_chars(), 3);
        assert!(text.has_surrogates());
        assert_eq!(
            text.code_points().collect::<Vec<_>>(),
            vec![0x61, 0xD83D, 0x62]
        );
        let back = PyStr::from_generalized_utf8(text.as_bytes().to_vec()).expect("well formed");
        assert_eq!(back, text);
        assert_eq!(text.to_string_lossy(), "a\u{FFFD}b");
    }

    #[test]
    fn strip_removes_python_spaces_only() {
        let text = PyStr::from("\u{1c} \u{a0}x y\u{3000}\n");
        assert_eq!(text.strip().as_str(), Some("x y"));
        let kept = PyStr::from("\u{200b}x");
        assert_eq!(kept.strip(), kept);
    }

    #[test]
    fn malformed_bytes_are_refused() {
        assert!(PyStr::from_generalized_utf8(vec![0xC0, 0x80]).is_err());
        assert!(PyStr::from_generalized_utf8(vec![0xE2, 0x82]).is_err());
        assert!(PyStr::from_generalized_utf8(vec![0xF4, 0x90, 0x80, 0x80]).is_err());
    }

    #[test]
    fn last_chars_counts_code_points() {
        let text = PyStr::from("абвгд");
        assert_eq!(text.last_chars(2).as_str(), Some("гд"));
        assert_eq!(text.last_chars(9).as_str(), Some("абвгд"));
    }
}
