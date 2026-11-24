// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `json.loads` of CPython 3.12 to 3.15, decision for decision.
//!
//! The scanner is the C accelerator's (`Modules/_json.c`): what it accepts
//! (`NaN`, `Infinity`, `-Infinity`, lone surrogates from `\ud800` escapes
//! and raw ones, a repeated key keeping its first place and last value),
//! what it refuses, and the message and position of every refusal (3.13
//! added "Illegal trailing comma ..."; 3.12 reports what it expected after
//! the comma; 3.15 reads a `\uXXXX` escape that ends the document and calls
//! the string unterminated), which
//! `JSONDecodeError` writes as `"<msg>: line L column C (char P)"` with
//! positions in code points. An integer longer than the interpreter's digit
//! limit is the `ValueError` `int()` raises, not a decode error.
//!
//! Containers are walked with an explicit stack. The values are still
//! dropped, compared and converted recursively, so a document nested past
//! [`NATIVE_NESTING_LIMIT`] is refused with the `RecursionError` the
//! reference raises when its own stack runs out (CPython 3.14 gets to some
//! tens of thousands of levels, depending on the thread's stack); the
//! module's parsers bound the depth far below either before parsing.

use std::fmt;

use super::bigint::Int;
use super::host;
use super::pystr::{PyStr, count_chars, has_chars, push_code_point};
use super::value::{Dict, Key, Value};

/// A refusal of the scanner: `json.JSONDecodeError`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct DecodeError {
    /// The unformatted message (`JSONDecodeError.msg`).
    pub msg: &'static str,
    /// Code point index of the failure (`JSONDecodeError.pos`).
    pub pos: usize,
    /// The line of the error, from 1.
    pub lineno: usize,
    /// The column of the error, from 1.
    pub colno: usize,
}

impl DecodeError {
    fn at(msg: &'static str, doc: &[u8], byte_pos: usize) -> Self {
        let pos = count_chars(&doc[..byte_pos]);
        let before = &doc[..byte_pos];
        let lineno = before.iter().filter(|byte| **byte == b'\n').count() + 1;
        let colno = match before.iter().rposition(|byte| *byte == b'\n') {
            Some(newline) => pos - count_chars(&doc[..newline]),
            None => pos + 1,
        };
        Self {
            msg,
            pos,
            lineno,
            colno,
        }
    }
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "{}: line {} column {} (char {})",
            self.msg, self.lineno, self.colno, self.pos
        )
    }
}

/// Nesting at which [`loads`] answers `RecursionError` instead of building
/// a value too deep for a native thread's stack to drop.
pub const NATIVE_NESTING_LIMIT: usize = 5_000;

/// Why `json.loads` raised.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LoadsError {
    /// `json.JSONDecodeError`.
    Decode(DecodeError),
    /// The `ValueError` of an integer past the digit limit.
    IntDigits {
        /// How many digits the integer has.
        digits: usize,
        /// The most digits allowed.
        limit: usize,
    },
    /// The `RecursionError` of a document nested too deep; `object` says
    /// which kind of container crossed the limit.
    Recursion {
        /// Whether the container was an object (else an array).
        object: bool,
    },
}

impl fmt::Display for LoadsError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => error.fmt(f),
            Self::IntDigits { digits, limit } => write!(
                f,
                "Exceeds the limit ({limit} digits) for integer string conversion: value has \
                 {digits} digits; use sys.set_int_max_str_digits() to increase the limit"
            ),
            Self::Recursion { object } => write!(
                f,
                "maximum recursion depth exceeded while decoding a JSON {} from a unicode string",
                if *object { "object" } else { "array" }
            ),
        }
    }
}

impl std::error::Error for LoadsError {}

/// The CPython 3 minor version whose scanner names a trailing comma.
const TRAILING_COMMA_MINOR: u32 = 13;

/// The CPython 3 minor version whose scanner takes a `\uXXXX` escape that
/// ends the document: up to 3.14 it asks for one more character after the
/// four digits (and, to join a surrogate pair, for one more after the
/// second escape), and refuses with "Invalid \uXXXX escape" what 3.15 reads
/// on and refuses as an unterminated string.
const HEX_ESCAPE_AT_END_MINOR: u32 = 15;

/// Bytes of the UTF-8 byte order mark, U+FEFF.
const BOM: &[u8] = b"\xEF\xBB\xBF";

const fn is_json_space(byte: u8) -> bool {
    matches!(byte, b' ' | b'\t' | b'\n' | b'\r')
}

/// A scan step: a value and the index after it, a refusal, or the
/// scanner's `StopIteration` - "no value starts here" - carrying the index.
enum Scan {
    Error(LoadsError),
    Stop(usize),
}

impl From<LoadsError> for Scan {
    fn from(error: LoadsError) -> Self {
        Self::Error(error)
    }
}

/// An open container.
enum Frame {
    List(Vec<Value>),
    Dict(Dict, Key),
}

struct Scanner<'a> {
    doc: &'a [u8],
}

impl<'a> Scanner<'a> {
    fn error(&self, msg: &'static str, byte_pos: usize) -> Scan {
        Scan::Error(LoadsError::Decode(DecodeError::at(msg, self.doc, byte_pos)))
    }

    fn skip_space(&self, mut idx: usize) -> usize {
        while idx < self.doc.len() && is_json_space(self.doc[idx]) {
            idx += 1;
        }
        idx
    }

    fn at(&self, idx: usize) -> Option<u8> {
        self.doc.get(idx).copied()
    }

    /// `scanstring_unicode` with `strict`: `end` is the index after the
    /// opening quote.
    fn scan_string(&self, mut end: usize) -> Result<(PyStr, usize), Scan> {
        let doc = self.doc;
        let len = doc.len();
        let begin = end - 1;
        let mut out: Vec<u8> = Vec::new();
        loop {
            let mut next = end;
            let mut found = 0u8;
            while next < len {
                let byte = doc[next];
                if byte == b'"' || byte == b'\\' {
                    found = byte;
                    break;
                }
                if byte <= 0x1F {
                    return Err(self.error("Invalid control character at", next));
                }
                next += 1;
            }
            if found != b'"' && found != b'\\' {
                return Err(self.error("Unterminated string starting at", begin));
            }
            out.extend_from_slice(&doc[end..next]);
            next += 1;
            if found == b'"' {
                end = next;
                break;
            }
            if next == len {
                return Err(self.error("Unterminated string starting at", begin));
            }
            let escaped = doc[next];
            if escaped != b'u' {
                end = next + 1;
                let mapped = match escaped {
                    b'"' => b'"',
                    b'\\' => b'\\',
                    b'/' => b'/',
                    b'b' => 0x08,
                    b'f' => 0x0C,
                    b'n' => b'\n',
                    b'r' => b'\r',
                    b't' => b'\t',
                    _ => return Err(self.error("Invalid \\escape", end - 2)),
                };
                out.push(mapped);
                continue;
            }
            next += 1;
            // Four hex digits and, before 3.15, at least one character after them.
            let at_end_allowed = host::python_at_least(HEX_ESCAPE_AT_END_MINOR);
            if !has_chars(doc, next, if at_end_allowed { 4 } else { 5 }) {
                return Err(self.error("Invalid \\uXXXX escape", next - 1));
            }
            let Some(mut code) = hex4(doc, next) else {
                return Err(self.error("Invalid \\uXXXX escape", next - 1));
            };
            end = next + 4;
            next = end;
            if (0xD800..=0xDBFF).contains(&code)
                && has_chars(doc, end, if at_end_allowed { 6 } else { 7 })
                && doc[next] == b'\\'
                && doc[next + 1] == b'u'
            {
                let Some(low) = hex4(doc, next + 2) else {
                    return Err(self.error("Invalid \\uXXXX escape", next + 1));
                };
                if (0xDC00..=0xDFFF).contains(&low) {
                    code = 0x1_0000 + (((code - 0xD800) << 10) | (low - 0xDC00));
                    end += 6;
                }
            }
            push_code_point(&mut out, code);
        }
        Ok((PyStr::from_bytes_unchecked(out), end))
    }

    /// `_match_number_unicode`.
    fn scan_number(&self, start: usize) -> Result<(Value, usize), Scan> {
        let doc = self.doc;
        let digit = |idx: usize| doc.get(idx).is_some_and(u8::is_ascii_digit);
        let mut idx = start;
        if doc[idx] == b'-' {
            idx += 1;
            if idx >= doc.len() {
                return Err(Scan::Stop(start));
            }
        }
        match doc[idx] {
            b'1'..=b'9' => {
                idx += 1;
                while digit(idx) {
                    idx += 1;
                }
            }
            b'0' => idx += 1,
            _ => return Err(Scan::Stop(start)),
        }
        let mut is_float = false;
        if idx + 1 < doc.len() && doc[idx] == b'.' && digit(idx + 1) {
            is_float = true;
            idx += 2;
            while digit(idx) {
                idx += 1;
            }
        }
        if idx + 1 < doc.len() && (doc[idx] == b'e' || doc[idx] == b'E') {
            let e_start = idx;
            idx += 1;
            if idx + 1 < doc.len() && (doc[idx] == b'-' || doc[idx] == b'+') {
                idx += 1;
            }
            while digit(idx) {
                idx += 1;
            }
            if digit(idx - 1) {
                is_float = true;
            } else {
                idx = e_start;
            }
        }
        let text = &doc[start..idx];
        if is_float {
            // The text is ASCII by construction.
            let value = std::str::from_utf8(text)
                .ok()
                .and_then(|text| text.parse::<f64>().ok())
                .unwrap_or(f64::NAN);
            return Ok((Value::Float(value), idx));
        }
        let (negative, digits) = match text.split_first() {
            Some((b'-', rest)) => (true, rest),
            _ => (false, text),
        };
        if let Some(limit) = host::digit_limit_exceeded(digits.len()) {
            return Err(Scan::Error(LoadsError::IntDigits {
                digits: digits.len(),
                limit,
            }));
        }
        Ok((Value::Int(Int::from_decimal(digits, negative)), idx))
    }

    /// A scalar at `idx`, or the opening of a container (`Ok(None)`).
    fn scan_scalar(&self, idx: usize) -> Result<Option<(Value, usize)>, Scan> {
        let doc = self.doc;
        let len = doc.len();
        let starts = |word: &[u8]| doc[idx..].starts_with(word);
        match doc[idx] {
            b'"' => {
                return self
                    .scan_string(idx + 1)
                    .map(|(text, end)| Some((Value::Str(text), end)));
            }
            b'{' | b'[' => return Ok(None),
            b'n' if idx + 3 < len && starts(b"null") => return Ok(Some((Value::None, idx + 4))),
            b't' if idx + 3 < len && starts(b"true") => {
                return Ok(Some((Value::Bool(true), idx + 4)));
            }
            b'f' if idx + 4 < len && starts(b"false") => {
                return Ok(Some((Value::Bool(false), idx + 5)));
            }
            b'N' if idx + 2 < len && starts(b"NaN") => {
                return Ok(Some((Value::Float(f64::NAN), idx + 3)));
            }
            b'I' if idx + 7 < len && starts(b"Infinity") => {
                return Ok(Some((Value::Float(f64::INFINITY), idx + 8)));
            }
            b'-' if idx + 8 < len && starts(b"-Infinity") => {
                return Ok(Some((Value::Float(f64::NEG_INFINITY), idx + 9)));
            }
            _ => {}
        }
        self.scan_number(idx).map(Some)
    }

    /// Read the key of an object member starting at `idx` (which must be a
    /// quote), the colon and the space after it; the index of the value.
    fn scan_key(&self, idx: usize) -> Result<(Key, usize), Scan> {
        if self.at(idx) != Some(b'"') {
            return Err(self.error("Expecting property name enclosed in double quotes", idx));
        }
        let (key, after) = self.scan_string(idx + 1)?;
        let colon = self.skip_space(after);
        if self.at(colon) != Some(b':') {
            return Err(self.error("Expecting ':' delimiter", colon));
        }
        Ok((Key::Str(key), self.skip_space(colon + 1)))
    }

    /// `scan_once_unicode` from `idx`, containers included.
    fn scan_once(&self, mut idx: usize) -> Result<(Value, usize), Scan> {
        let mut stack: Vec<Frame> = Vec::new();
        'value: loop {
            if idx >= self.doc.len() {
                return Err(Scan::Stop(idx));
            }
            let (mut value, mut end) = match self.scan_scalar(idx)? {
                Some(found) => found,
                None => {
                    let opener = self.doc[idx];
                    if stack.len() >= NATIVE_NESTING_LIMIT {
                        return Err(Scan::Error(LoadsError::Recursion {
                            object: opener == b'{',
                        }));
                    }
                    let inner = self.skip_space(idx + 1);
                    if opener == b'{' {
                        if self.at(inner) == Some(b'}') {
                            (Value::Dict(Dict::new()), inner + 1)
                        } else {
                            let (key, value_at) = self.scan_key(inner)?;
                            stack.push(Frame::Dict(Dict::new(), key));
                            idx = value_at;
                            continue 'value;
                        }
                    } else if self.at(inner) == Some(b']') {
                        (Value::List(Vec::new()), inner + 1)
                    } else {
                        stack.push(Frame::List(Vec::new()));
                        idx = inner;
                        continue 'value;
                    }
                }
            };
            // Hand the value to the open containers, closing those that end.
            loop {
                let Some(frame) = stack.last_mut() else {
                    return Ok((value, end));
                };
                let after = self.skip_space(end);
                match frame {
                    Frame::List(items) => {
                        items.push(value);
                        if self.at(after) == Some(b']') {
                            let Some(Frame::List(items)) = stack.pop() else {
                                unreachable!("the top frame is a list")
                            };
                            value = Value::List(items);
                            end = after + 1;
                            continue;
                        }
                        if self.at(after) != Some(b',') {
                            return Err(self.error("Expecting ',' delimiter", after));
                        }
                        let next = self.skip_space(after + 1);
                        if self.at(next) == Some(b']')
                            && host::python_at_least(TRAILING_COMMA_MINOR)
                        {
                            return Err(
                                self.error("Illegal trailing comma before end of array", after)
                            );
                        }
                        idx = next;
                        continue 'value;
                    }
                    Frame::Dict(dict, key) => {
                        dict.insert(std::mem::replace(key, Key::None), value);
                        if self.at(after) == Some(b'}') {
                            let Some(Frame::Dict(dict, _)) = stack.pop() else {
                                unreachable!("the top frame is a dict")
                            };
                            value = Value::Dict(dict);
                            end = after + 1;
                            continue;
                        }
                        if self.at(after) != Some(b',') {
                            return Err(self.error("Expecting ',' delimiter", after));
                        }
                        let next = self.skip_space(after + 1);
                        if self.at(next) == Some(b'}')
                            && host::python_at_least(TRAILING_COMMA_MINOR)
                        {
                            return Err(
                                self.error("Illegal trailing comma before end of object", after)
                            );
                        }
                        let (next_key, value_at) = self.scan_key(next)?;
                        *key = next_key;
                        idx = value_at;
                        continue 'value;
                    }
                }
            }
        }
    }
}

fn hex4(doc: &[u8], from: usize) -> Option<u32> {
    let digits = doc.get(from..from + 4)?;
    let mut code = 0u32;
    for byte in digits {
        // A byte of a multi-byte character is not a hex digit either.
        code = (code << 4) | char::from(*byte).to_digit(16)?;
    }
    Some(code)
}

/// `json.loads(text)` for text in generalised UTF-8 (see [`PyStr`]).
pub fn loads_bytes(doc: &[u8]) -> Result<Value, LoadsError> {
    let scanner = Scanner { doc };
    let fail = |scan: Scan| match scan {
        Scan::Error(error) => error,
        Scan::Stop(at) => LoadsError::Decode(DecodeError::at("Expecting value", doc, at)),
    };
    if doc.starts_with(BOM) {
        return Err(LoadsError::Decode(DecodeError::at(
            "Unexpected UTF-8 BOM (decode using utf-8-sig)",
            doc,
            0,
        )));
    }
    let start = scanner.skip_space(0);
    let (value, end) = scanner.scan_once(start).map_err(fail)?;
    let end = scanner.skip_space(end);
    if end != doc.len() {
        return Err(LoadsError::Decode(DecodeError::at("Extra data", doc, end)));
    }
    Ok(value)
}

/// `json.loads(text)`.
pub fn loads(text: &PyStr) -> Result<Value, LoadsError> {
    loads_bytes(text.as_bytes())
}

/// `json.loads` for code that wants plain JSON: the reference's leniency
/// (`NaN`, `Infinity`, lone surrogates) accepted, then mapped as
/// [`Value::to_serde_lossy`] maps it - a lone surrogate to U+FFFD, a
/// non-finite float to `null`. A strict `serde_json::from_str` refuses
/// those documents outright and loses what the reference keeps.
pub fn loads_lenient(text: &str) -> Result<serde_json::Value, LoadsError> {
    loads_bytes(text.as_bytes()).map(|value| value.to_serde_lossy())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Python314;

    impl host::PythonHost for Python314 {
        fn python_minor(&self) -> u32 {
            14
        }
    }

    static PYTHON_314: Python314 = Python314;

    struct Python312;

    impl host::PythonHost for Python312 {
        fn python_minor(&self) -> u32 {
            12
        }
    }

    static PYTHON_312: Python312 = Python312;

    struct Python315;

    impl host::PythonHost for Python315 {
        fn python_minor(&self) -> u32 {
            15
        }
    }

    static PYTHON_315: Python315 = Python315;

    fn message(text: &str) -> String {
        host::with_host(&PYTHON_314, || {
            loads(&PyStr::from(text))
                .map(|value| format!("{value:?}"))
                .unwrap_or_else(|error| error.to_string())
        })
    }

    /// With no host installed (a turn on a worker of the runtime) the
    /// parsers answer as the interpreter the binding named, and before any
    /// did, as the gate's reference: CPython 3.14.
    #[test]
    fn without_a_host_the_default_interpreter_answers() {
        assert_eq!(host::default_python_minor(), host::DEFAULT_PYTHON_MINOR);
        assert_eq!(host::DEFAULT_PYTHON_MINOR, 14);
        let refusal = loads(&PyStr::from("[1,]"))
            .expect_err("refused")
            .to_string();
        assert_eq!(
            refusal,
            "Illegal trailing comma before end of array: line 1 column 3 (char 2)"
        );
    }

    #[test]
    fn cpython_3_12_reports_what_it_expected_after_a_trailing_comma() {
        let refusal = |text: &str| {
            host::with_host(&PYTHON_312, || {
                loads(&PyStr::from(text)).expect_err("refused").to_string()
            })
        };
        assert_eq!(
            refusal("{\"a\": 1,}"),
            "Expecting property name enclosed in double quotes: line 1 column 9 (char 8)"
        );
        assert_eq!(refusal("[1,]"), "Expecting value: line 1 column 4 (char 3)");
    }

    /// CPython 3.15 reads a `\uXXXX` escape that ends the document and refuses
    /// the string as unterminated; 3.14 asks for one more character first.
    #[test]
    fn cpython_3_15_takes_an_escape_that_ends_the_document() {
        let refusal = |python: &'static dyn host::PythonHost, text: &str| {
            host::with_host(python, || {
                loads(&PyStr::from(text)).expect_err("refused").to_string()
            })
        };
        let unterminated = "Unterminated string starting at: line 1 column 1 (char 0)";
        for text in [
            "\"\\u0041",
            "\"\\u0041\\ude00",
            "\"\\ud83d",
            "\"\\ud83d\\ude00",
        ] {
            assert_eq!(refusal(&PYTHON_315, text), unterminated, "{text:?}");
            assert!(
                refusal(&PYTHON_314, text).starts_with("Invalid \\uXXXX escape: "),
                "{text:?}"
            );
            assert!(
                refusal(&PYTHON_312, text).starts_with("Invalid \\uXXXX escape: "),
                "{text:?}"
            );
        }
        // Too short for four digits is still the escape's refusal.
        assert_eq!(
            refusal(&PYTHON_315, "\"\\u12"),
            "Invalid \\uXXXX escape: line 1 column 3 (char 2)"
        );
        // A closed string is read alike by both.
        for python in [
            &PYTHON_312 as &'static dyn host::PythonHost,
            &PYTHON_314,
            &PYTHON_315,
        ] {
            let value = host::with_host(python, || {
                loads(&PyStr::from("\"\\ud83d\\ude00\"")).expect("parses")
            });
            assert_eq!(
                value.as_pystr().expect("a string").as_str(),
                Some("\u{1F600}")
            );
        }
    }

    #[test]
    fn refusals_carry_cpython_messages_and_positions() {
        let cases = [
            (
                "{\"a\": 1,}",
                "Illegal trailing comma before end of object: line 1 column 8 (char 7)",
            ),
            (
                "[1,]",
                "Illegal trailing comma before end of array: line 1 column 3 (char 2)",
            ),
            (
                "{\"a\" 1}",
                "Expecting ':' delimiter: line 1 column 6 (char 5)",
            ),
            ("[1 2]", "Expecting ',' delimiter: line 1 column 4 (char 3)"),
            ("\"\\x\"", "Invalid \\escape: line 1 column 2 (char 1)"),
            ("-", "Expecting value: line 1 column 1 (char 0)"),
            ("1.", "Extra data: line 1 column 2 (char 1)"),
            ("1e+", "Extra data: line 1 column 2 (char 1)"),
            ("[", "Expecting value: line 1 column 2 (char 1)"),
            (
                "{",
                "Expecting property name enclosed in double quotes: line 1 column 2 (char 1)",
            ),
            ("", "Expecting value: line 1 column 1 (char 0)"),
            (" ", "Expecting value: line 1 column 2 (char 1)"),
            (
                "\u{feff}1",
                "Unexpected UTF-8 BOM (decode using utf-8-sig): line 1 column 1 (char 0)",
            ),
            (
                "\"a\u{1}\"",
                "Invalid control character at: line 1 column 3 (char 2)",
            ),
            (
                "\"\\u12\"",
                "Invalid \\uXXXX escape: line 1 column 3 (char 2)",
            ),
            (
                "\"abc",
                "Unterminated string starting at: line 1 column 1 (char 0)",
            ),
            ("[1,2", "Expecting ',' delimiter: line 1 column 5 (char 4)"),
            ("{\"a\":", "Expecting value: line 1 column 6 (char 5)"),
            (
                "\"\\ud800\\uzzzz\"",
                "Invalid \\uXXXX escape: line 1 column 9 (char 8)",
            ),
            ("[\"é\",\n x]", "Expecting value: line 2 column 2 (char 7)"),
        ];
        for (text, expected) in cases {
            assert_eq!(message(text), expected, "{text:?}");
        }
    }

    #[test]
    fn the_leniency_of_the_reference_is_kept() {
        let value = loads(&PyStr::from(
            "[NaN, -Infinity, \"\\ud800\", \"\\ud83d\\ude00\"]",
        ))
        .expect("parses");
        let items = value.as_list().expect("a list");
        assert!(matches!(items[0], Value::Float(nan) if nan.is_nan()));
        assert!(matches!(items[1], Value::Float(inf) if inf == f64::NEG_INFINITY));
        assert_eq!(
            items[2]
                .as_pystr()
                .map(|text| text.code_points().collect::<Vec<_>>()),
            Some(vec![0xD800])
        );
        assert_eq!(items[3], Value::str("\u{1F600}"));
        let dict = loads(&PyStr::from("{\"a\": 1, \"b\": 2, \"a\": 3}")).expect("parses");
        let keys: Vec<_> = dict.as_dict().expect("dict").keys().cloned().collect();
        assert_eq!(keys, vec![Key::str("a"), Key::str("b")]);
        assert_eq!(dict.get("a"), Some(&Value::int(3)));
    }

    #[test]
    fn a_long_integer_is_the_value_error_of_int() {
        let text = "1".repeat(5000);
        let error = loads(&PyStr::from(text.as_str())).expect_err("too long");
        assert_eq!(
            error.to_string(),
            "Exceeds the limit (4300 digits) for integer string conversion: value has 5000 \
             digits; use sys.set_int_max_str_digits() to increase the limit"
        );
        let long = format!("-{}", "9".repeat(30));
        assert_eq!(
            loads(&PyStr::from(long.as_str())).map(|value| format!("{value:?}")),
            Ok(format!("Int({long})"))
        );
    }

    #[test]
    fn deep_documents_are_refused_before_the_stack_runs_out() {
        let nest = |depth: usize| format!("{}{}", "[".repeat(depth), "]".repeat(depth));
        assert!(loads(&PyStr::from(nest(NATIVE_NESTING_LIMIT).as_str())).is_ok());
        assert_eq!(
            loads(&PyStr::from(nest(NATIVE_NESTING_LIMIT + 1).as_str())),
            Err(LoadsError::Recursion { object: false })
        );
        assert!(loads(&PyStr::from(nest(200_000).as_str())).is_err());
    }

    #[test]
    fn the_lenient_form_maps_what_serde_refuses() {
        assert_eq!(
            loads_lenient("{\"n\": NaN, \"s\": \"x\\ud83d y\"}").expect("parses"),
            serde_json::json!({"n": null, "s": "x\u{FFFD} y"})
        );
    }
}
