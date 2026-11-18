// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `ast.literal_eval` of CPython 3.14 on text, for the literal rescue of
//! `_parse_any`: a small model writes `{'a': 1, 'b': True}` where JSON wants
//! `{"a": 1, "b": true}`.
//!
//! What the rescue accepts is decided by three layers of the interpreter,
//! all reproduced here: the tokenizer (string prefixes and escapes, number
//! forms with underscores, implicit concatenation, comments, line
//! continuations, indentation of the logical line, at most 200 nested
//! brackets, no NUL, no surrogate in the source), the grammar of an `eval`
//! input, and `literal_eval`'s own walk (constants, tuples, lists, sets,
//! dicts, `set()`, a signed number, a real number plus or minus an
//! imaginary literal). Every other input is refused; the refusal's kind is
//! kept (`SyntaxError`, `ValueError`, `TypeError`, and the `OverflowError`
//! of an integer too large for `1e999999 + 1j`, which the reference does not
//! catch), its text is a description, not CPython's.
//!
//! The interpreter-dependent parts - `SyntaxWarning` filters, `\N{...}`
//! names, NFKC identifiers, the integer digit limit - are asked of the
//! current [`super::host::PythonHost`].

use std::fmt;

use indexmap::IndexMap;

use super::bigint::Int;
use super::host;
use super::pystr::PyStr;
use super::value::{Dict, Key, Value};

/// Nested brackets the tokenizer allows (`MAXLEVEL`).
pub const MAX_BRACKET_LEVEL: usize = 200;
/// The CPython 3 minor version that rewords the invalid-escape warning and
/// subtracts a complex number from a real one without an imaginary part.
const REWORDED_WARNING_MINOR: u32 = 14;
const MIXED_MODE_COMPLEX_MINOR: u32 = 14;
/// Tab stops of the indentation count.
const TAB_SIZE: usize = 8;

/// The kind of exception the reference sees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LiteralErrorKind {
    /// `SyntaxError`.
    Syntax,
    /// `ValueError`.
    Value,
    /// `TypeError`.
    Type,
    /// Not caught by the rescue: it reaches the caller as `OverflowError`.
    Overflow,
}

/// A refusal of the literal rescue.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct LiteralError {
    /// Which exception the reference raises.
    pub kind: LiteralErrorKind,
    /// Its message.
    pub message: String,
}

impl fmt::Display for LiteralError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for LiteralError {}

fn syntax(message: impl Into<String>) -> LiteralError {
    LiteralError {
        kind: LiteralErrorKind::Syntax,
        message: message.into(),
    }
}

fn malformed() -> LiteralError {
    LiteralError {
        kind: LiteralErrorKind::Value,
        message: "malformed node or string".to_string(),
    }
}

/// A value `literal_eval` returns.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub enum Literal {
    /// `None`.
    None,
    /// A `bool`.
    Bool(bool),
    /// An `int`.
    Int(Int),
    /// A `float`.
    Float(f64),
    /// A `complex`: the real and the imaginary part.
    Complex(f64, f64),
    /// A `str`.
    Str(PyStr),
    /// A `bytes`.
    Bytes(Vec<u8>),
    /// `...`.
    Ellipsis,
    /// A `tuple`.
    Tuple(Vec<Literal>),
    /// A `list`.
    List(Vec<Literal>),
    /// A set; its members are only checked to be hashable.
    Set(usize),
    /// A dict: a repeated key keeps its first place and its last value.
    Dict(IndexMap<Key, Literal>),
}

// --- tokens ------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum StrKind {
    Str,
    Bytes,
    /// An f-string or t-string: never a constant.
    Formatted,
}

#[derive(Debug, Clone)]
enum Token {
    Int(Int),
    Float(f64),
    Imaginary(f64),
    Str {
        kind: StrKind,
        text: PyStr,
        bytes: Vec<u8>,
    },
    Name(String),
    Ellipsis,
    Op(char),
    Newline,
    End,
}

struct Tokenizer<'a> {
    chars: &'a [char],
    pos: usize,
    line: usize,
    brackets: Vec<char>,
    at_line_start: bool,
}

const fn is_name_char(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_' || !c.is_ascii()
}

impl<'a> Tokenizer<'a> {
    fn peek(&self, offset: usize) -> Option<char> {
        self.chars.get(self.pos + offset).copied()
    }

    fn bump(&mut self) -> Option<char> {
        let c = self.chars.get(self.pos).copied();
        if let Some(c) = c {
            self.pos += 1;
            if c == '\n' {
                self.line += 1;
            }
        }
        c
    }

    /// Indentation of a logical line at bracket level 0: a line that is not
    /// blank must start in column 0.
    fn indentation(&mut self) -> Result<(), LiteralError> {
        loop {
            let mut column = 0;
            while let Some(c) = self.peek(0) {
                match c {
                    ' ' => column += 1,
                    '\t' => column = (column / TAB_SIZE + 1) * TAB_SIZE,
                    '\x0c' => column = 0,
                    _ => break,
                }
                self.pos += 1;
            }
            match self.peek(0) {
                Some('#') => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.pos += 1;
                    }
                }
                Some('\n') => {
                    self.bump();
                }
                _ => {
                    if column > 0 {
                        return Err(syntax("unexpected indent"));
                    }
                    self.at_line_start = false;
                    return Ok(());
                }
            }
        }
    }

    fn next(&mut self) -> Result<(Token, usize), LiteralError> {
        loop {
            if self.at_line_start && self.brackets.is_empty() {
                self.indentation()?;
            }
            while matches!(self.peek(0), Some(' ' | '\t' | '\x0c')) {
                self.pos += 1;
            }
            let line = self.line;
            let Some(c) = self.peek(0) else {
                if !self.brackets.is_empty() {
                    return Err(syntax("unexpected EOF while parsing"));
                }
                return Ok((Token::End, line));
            };
            match c {
                '#' => {
                    while self.peek(0).is_some_and(|c| c != '\n') {
                        self.pos += 1;
                    }
                }
                '\\' => {
                    if self.peek(1) != Some('\n') {
                        return Err(syntax(if self.peek(1).is_none() {
                            "unexpected EOF while parsing"
                        } else {
                            "unexpected character after line continuation character"
                        }));
                    }
                    self.bump();
                    self.bump();
                    if self.peek(0).is_none() {
                        return Err(syntax("unexpected EOF while parsing"));
                    }
                }
                '\n' => {
                    self.bump();
                    if self.brackets.is_empty() {
                        self.at_line_start = true;
                        return Ok((Token::Newline, line));
                    }
                }
                '0'..='9' => return self.number().map(|token| (token, line)),
                '.' => {
                    if self.peek(1).is_some_and(|c| c.is_ascii_digit()) {
                        return self.number().map(|token| (token, line));
                    }
                    if self.peek(1) == Some('.') && self.peek(2) == Some('.') {
                        self.pos += 3;
                        return Ok((Token::Ellipsis, line));
                    }
                    return Err(syntax("invalid syntax"));
                }
                '"' | '\'' => return self.string(String::new()).map(|token| (token, line)),
                '(' | '[' | '{' => {
                    if self.brackets.len() >= MAX_BRACKET_LEVEL {
                        return Err(syntax("too many nested parentheses"));
                    }
                    self.brackets.push(c);
                    self.pos += 1;
                    return Ok((Token::Op(c), line));
                }
                ')' | ']' | '}' => {
                    let opener = match c {
                        ')' => '(',
                        ']' => '[',
                        _ => '{',
                    };
                    if self.brackets.pop() != Some(opener) {
                        return Err(syntax(format!("unmatched '{c}'")));
                    }
                    self.pos += 1;
                    return Ok((Token::Op(c), line));
                }
                ',' | ':' | '+' | '-' => {
                    self.pos += 1;
                    return Ok((Token::Op(c), line));
                }
                c if is_name_char(c) => {
                    let start = self.pos;
                    while self.peek(0).is_some_and(is_name_char) {
                        self.pos += 1;
                    }
                    let name: String = self.chars[start..self.pos].iter().collect();
                    if matches!(self.peek(0), Some('"' | '\'')) && is_string_prefix(&name) {
                        return self.string(name).map(|token| (token, line));
                    }
                    return Ok((Token::Name(name), line));
                }
                _ => return Err(syntax("invalid character")),
            }
        }
    }

    /// The digits of a run that allows single underscores between digits;
    /// `self.pos` is at the first digit.
    fn digit_run(
        &mut self,
        digit: impl Fn(char) -> bool,
        out: &mut String,
    ) -> Result<(), LiteralError> {
        loop {
            while let Some(c) = self.peek(0).filter(|c| digit(*c)) {
                out.push(c);
                self.pos += 1;
            }
            if self.peek(0) != Some('_') {
                return Ok(());
            }
            if !self.peek(1).is_some_and(&digit) {
                return Err(syntax("invalid decimal literal"));
            }
            self.pos += 1;
        }
    }

    /// After a number: an ASCII letter, digit or underscore glued to it is
    /// an invalid literal.
    fn end_of_number(&self, kind: &str) -> Result<(), LiteralError> {
        if self
            .peek(0)
            .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            return Err(syntax(format!("invalid {kind} literal")));
        }
        Ok(())
    }

    fn number(&mut self) -> Result<Token, LiteralError> {
        let first = self.peek(0).unwrap_or('0');
        let mut integer = String::new();
        if first == '0' && matches!(self.peek(1), Some('x' | 'X' | 'o' | 'O' | 'b' | 'B')) {
            let (radix, kind) = match self.peek(1) {
                Some('x' | 'X') => (16, "hexadecimal"),
                Some('o' | 'O') => (8, "octal"),
                _ => (2, "binary"),
            };
            self.pos += 2;
            let mut digits: Vec<u8> = Vec::new();
            loop {
                if self.peek(0) == Some('_') {
                    self.pos += 1;
                }
                if !self.peek(0).is_some_and(|c| c.is_digit(radix)) {
                    return Err(syntax(format!("invalid {kind} literal")));
                }
                while let Some(value) = self.peek(0).and_then(|c| c.to_digit(radix)) {
                    digits.push(u8::try_from(value).unwrap_or(0));
                    self.pos += 1;
                }
                if self.peek(0) != Some('_') {
                    break;
                }
            }
            if radix != 16 && self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                return Err(syntax(format!("invalid digit in {kind} literal")));
            }
            self.end_of_number(kind)?;
            return Ok(Token::Int(Int::from_radix(&digits, radix, false)));
        }
        let mut leading_zero_digits = false;
        if first == '.' {
            // A fraction without integer digits.
        } else if first == '0' {
            // Zeros, single underscores between them, then maybe digits.
            loop {
                if self.peek(0) == Some('_') {
                    if !self.peek(1).is_some_and(|c| c.is_ascii_digit()) {
                        return Err(syntax("invalid decimal literal"));
                    }
                    self.pos += 1;
                }
                if self.peek(0) != Some('0') {
                    break;
                }
                integer.push('0');
                self.pos += 1;
            }
            if self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                leading_zero_digits = true;
                self.digit_run(|c| c.is_ascii_digit(), &mut integer)?;
            }
        } else {
            self.digit_run(|c| c.is_ascii_digit(), &mut integer)?;
        }
        let mut text = integer.clone();
        let mut is_float = false;
        if self.peek(0) == Some('.') {
            is_float = true;
            self.pos += 1;
            text.push('.');
            if self.peek(0).is_some_and(|c| c.is_ascii_digit()) {
                self.digit_run(|c| c.is_ascii_digit(), &mut text)?;
            }
        }
        if matches!(self.peek(0), Some('e' | 'E')) {
            let sign = matches!(self.peek(1), Some('+' | '-'));
            let digit_at = if sign { 2 } else { 1 };
            if !self.peek(digit_at).is_some_and(|c| c.is_ascii_digit()) {
                return Err(syntax("invalid decimal literal"));
            }
            is_float = true;
            text.push('e');
            if sign {
                text.push(self.peek(1).unwrap_or('+'));
            }
            self.pos += digit_at;
            self.digit_run(|c| c.is_ascii_digit(), &mut text)?;
        }
        if matches!(self.peek(0), Some('j' | 'J')) {
            self.pos += 1;
            self.end_of_number("imaginary")?;
            return Ok(Token::Imaginary(parse_float(&text)));
        }
        if is_float {
            self.end_of_number("decimal")?;
            return Ok(Token::Float(parse_float(&text)));
        }
        if leading_zero_digits {
            return Err(syntax(
                "leading zeros in decimal integer literals are not permitted",
            ));
        }
        self.end_of_number("decimal")?;
        let significant = integer.trim_start_matches('0');
        if host::digit_limit_exceeded(significant.len()).is_some() {
            return Err(syntax("Exceeds the limit for integer string conversion"));
        }
        Ok(Token::Int(Int::from_decimal(significant.as_bytes(), false)))
    }

    /// A string literal; `prefix` is already read and `self.pos` is at the
    /// opening quote.
    fn string(&mut self, prefix: String) -> Result<Token, LiteralError> {
        let lower = prefix.to_ascii_lowercase();
        let raw = lower.contains('r');
        let kind = if lower.contains('f') || lower.contains('t') {
            StrKind::Formatted
        } else if lower.contains('b') {
            StrKind::Bytes
        } else {
            StrKind::Str
        };
        let quote = self.peek(0).unwrap_or('"');
        let triple = self.peek(1) == Some(quote) && self.peek(2) == Some(quote);
        let quote_size = if triple { 3 } else { 1 };
        self.pos += quote_size;
        let start_line = self.line;
        let body_start = self.pos;
        let mut closing = 0;
        let body_end;
        loop {
            let Some(c) = self.bump() else {
                return Err(syntax("unterminated string literal"));
            };
            if c == '\n' && !triple {
                return Err(syntax("unterminated string literal"));
            }
            if c == quote {
                closing += 1;
                if closing == quote_size {
                    body_end = self.pos - quote_size;
                    break;
                }
                continue;
            }
            closing = 0;
            if c == '\\' && self.bump().is_none() {
                return Err(syntax("unterminated string literal"));
            }
        }
        let body = &self.chars[body_start..body_end];
        match kind {
            StrKind::Formatted => Ok(Token::Str {
                kind,
                text: PyStr::new(),
                bytes: Vec::new(),
            }),
            StrKind::Bytes => {
                if body.iter().any(|c| !c.is_ascii()) {
                    return Err(syntax("bytes can only contain ASCII literal characters"));
                }
                let bytes = if raw {
                    body.iter().map(|c| *c as u8).collect()
                } else {
                    decode_escapes(body, start_line, true)?.1
                };
                Ok(Token::Str {
                    kind,
                    text: PyStr::new(),
                    bytes,
                })
            }
            StrKind::Str => {
                let text = if raw {
                    let mut text = PyStr::new();
                    for c in body {
                        text.push(u32::from(*c));
                    }
                    text
                } else {
                    decode_escapes(body, start_line, false)?.0
                };
                Ok(Token::Str {
                    kind,
                    text,
                    bytes: Vec::new(),
                })
            }
        }
    }
}

fn is_string_prefix(name: &str) -> bool {
    matches!(
        name.to_ascii_lowercase().as_str(),
        "r" | "u" | "b" | "br" | "rb" | "f" | "fr" | "rf" | "t" | "tr" | "rt"
    )
}

fn parse_float(text: &str) -> f64 {
    text.parse::<f64>().unwrap_or(f64::NAN)
}

/// Decode the escapes of a non-raw literal body. Returns the text (a `str`
/// literal) or the bytes (a `bytes` literal).
fn decode_escapes(
    body: &[char],
    start_line: usize,
    bytes_literal: bool,
) -> Result<(PyStr, Vec<u8>), LiteralError> {
    let mut text = PyStr::new();
    let mut bytes: Vec<u8> = Vec::new();
    let emit = |cp: u32, text: &mut PyStr, bytes: &mut Vec<u8>| {
        if bytes_literal {
            bytes.push((cp & 0xFF) as u8);
        } else {
            text.push(cp);
        }
    };
    // The first invalid escape: its index in the body.
    let mut first_invalid: Option<usize> = None;
    let mut index = 0;
    while index < body.len() {
        let c = body[index];
        if c != '\\' {
            emit(u32::from(c), &mut text, &mut bytes);
            index += 1;
            continue;
        }
        let escape_at = index;
        index += 1;
        let Some(&next) = body.get(index) else {
            return Err(syntax("\\ at end of string"));
        };
        if !next.is_ascii() {
            // The compiler rewrites a non-ASCII character as a `\U` escape
            // before decoding, and the backslash before it as `\u005c`: a
            // literal backslash, with no warning.
            emit(0x5C, &mut text, &mut bytes);
            continue;
        }
        index += 1;
        let simple = match next {
            '\n' => Some(None),
            '\\' => Some(Some(0x5C)),
            '\'' => Some(Some(0x27)),
            '"' => Some(Some(0x22)),
            'a' => Some(Some(0x07)),
            'b' => Some(Some(0x08)),
            'f' => Some(Some(0x0C)),
            'n' => Some(Some(0x0A)),
            'r' => Some(Some(0x0D)),
            't' => Some(Some(0x09)),
            'v' => Some(Some(0x0B)),
            _ => None,
        };
        if let Some(mapped) = simple {
            if let Some(cp) = mapped {
                emit(cp, &mut text, &mut bytes);
            }
            continue;
        }
        match next {
            '0'..='7' => {
                let mut value = next.to_digit(8).unwrap_or(0);
                for _ in 0..2 {
                    match body.get(index).and_then(|c| c.to_digit(8)) {
                        Some(digit) => {
                            value = value * 8 + digit;
                            index += 1;
                        }
                        None => break,
                    }
                }
                if value > 0o377 && first_invalid.is_none() {
                    first_invalid = Some(escape_at);
                }
                emit(value, &mut text, &mut bytes);
            }
            'x' => {
                let digits = body.get(index..index + 2);
                let value = digits.and_then(|digits| {
                    digits
                        .iter()
                        .try_fold(0u32, |acc, c| c.to_digit(16).map(|d| acc * 16 + d))
                });
                let Some(value) = value else {
                    return Err(syntax("truncated \\xXX escape"));
                };
                index += 2;
                emit(value, &mut text, &mut bytes);
            }
            'u' | 'U' if !bytes_literal => {
                let width = if next == 'u' { 4 } else { 8 };
                let value = body.get(index..index + width).and_then(|digits| {
                    digits
                        .iter()
                        .try_fold(0u32, |acc, c| c.to_digit(16).map(|d| acc * 16 + d))
                });
                let Some(value) = value else {
                    return Err(syntax("truncated \\uXXXX escape"));
                };
                if value > 0x10_FFFF {
                    return Err(syntax("illegal Unicode character"));
                }
                index += width;
                emit(value, &mut text, &mut bytes);
            }
            'N' if !bytes_literal => {
                if body.get(index) != Some(&'{') {
                    return Err(syntax("malformed \\N character escape"));
                }
                let Some(close) = body[index + 1..].iter().position(|c| *c == '}') else {
                    return Err(syntax("malformed \\N character escape"));
                };
                if close == 0 {
                    return Err(syntax("malformed \\N character escape"));
                }
                let name: String = body[index + 1..index + 1 + close].iter().collect();
                let Some(cp) = host::current().unicode_name(&name) else {
                    return Err(syntax("unknown Unicode character name"));
                };
                index += close + 2;
                emit(cp, &mut text, &mut bytes);
            }
            other => {
                if first_invalid.is_none() {
                    first_invalid = Some(escape_at);
                }
                emit(0x5C, &mut text, &mut bytes);
                emit(u32::from(other), &mut text, &mut bytes);
            }
        }
    }
    if let Some(at) = first_invalid {
        let lineno = start_line + body[..at].iter().filter(|c| **c == '\n').count();
        let after = &body[at + 1..];
        let first = after.first().copied().unwrap_or('\\');
        let reworded = host::python_at_least(REWORDED_WARNING_MINOR);
        let message = if ('4'..='7').contains(&first) {
            let digits: String = after.iter().take(3).collect();
            if reworded {
                format!(
                    "\"\\{digits}\" is an invalid octal escape sequence. Such sequences will \
                     not work in the future. Did you mean \"\\\\{digits}\"? A raw string is \
                     also an option."
                )
            } else {
                format!("invalid octal escape sequence '\\{digits}'")
            }
        } else {
            // CPython prints the first byte of the character's UTF-8 form.
            let mut utf8 = [0u8; 4];
            let shown = char::from(first.encode_utf8(&mut utf8).as_bytes()[0]);
            if reworded {
                format!(
                    "\"\\{shown}\" is an invalid escape sequence. Such sequences will not work \
                     in the future. Did you mean \"\\\\{shown}\"? A raw string is also an \
                     option."
                )
            } else {
                format!("invalid escape sequence '\\{shown}'")
            }
        };
        if !host::current().syntax_warning(&message, lineno) {
            return Err(syntax(message));
        }
    }
    Ok((text, bytes))
}

// --- syntax tree ---------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Sign {
    Plus,
    Minus,
}

#[derive(Debug)]
enum Node {
    Constant(Literal),
    Tuple(Vec<Node>),
    List(Vec<Node>),
    Set(Vec<Node>),
    EmptySetCall,
    Dict(Vec<(Node, Node)>),
    Unary(Sign, Box<Node>),
    Binary(Box<Node>, Sign, Box<Node>),
    /// Any expression `literal_eval` refuses (a name, a call, a template).
    Other,
}

struct Parser<'a> {
    tokens: &'a [(Token, usize)],
    pos: usize,
}

impl Parser<'_> {
    fn peek(&self) -> &Token {
        &self.tokens[self.pos.min(self.tokens.len() - 1)].0
    }

    fn peek_at(&self, offset: usize) -> &Token {
        &self.tokens[(self.pos + offset).min(self.tokens.len() - 1)].0
    }

    fn is_op(&self, op: char) -> bool {
        matches!(self.peek(), Token::Op(c) if *c == op)
    }

    fn expect(&mut self, op: char) -> Result<(), LiteralError> {
        if self.is_op(op) {
            self.pos += 1;
            Ok(())
        } else {
            Err(syntax("invalid syntax"))
        }
    }

    fn starts_expression(&self) -> bool {
        matches!(
            self.peek(),
            Token::Int(_)
                | Token::Float(_)
                | Token::Imaginary(_)
                | Token::Str { .. }
                | Token::Name(_)
                | Token::Ellipsis
                | Token::Op('(' | '[' | '{' | '+' | '-')
        )
    }

    /// `star_expressions`: one expression, or a tuple of them.
    fn expressions(&mut self) -> Result<Node, LiteralError> {
        let first = self.expression()?;
        if !self.is_op(',') {
            return Ok(first);
        }
        let mut items = vec![first];
        while self.is_op(',') {
            self.pos += 1;
            if !self.starts_expression() {
                break;
            }
            items.push(self.expression()?);
        }
        Ok(Node::Tuple(items))
    }

    fn expression(&mut self) -> Result<Node, LiteralError> {
        crate::exec::stack::deep(|| {
            let left = self.unary()?;
            let sign = match self.peek() {
                Token::Op('+') => Sign::Plus,
                Token::Op('-') => Sign::Minus,
                _ => return Ok(left),
            };
            self.pos += 1;
            let right = self.unary()?;
            if self.is_op('+') || self.is_op('-') {
                // A longer sum is a tree of sums: never a literal.
                return Err(malformed());
            }
            Ok(Node::Binary(Box::new(left), sign, Box::new(right)))
        })
    }

    fn unary(&mut self) -> Result<Node, LiteralError> {
        crate::exec::stack::deep(|| {
            let sign = match self.peek() {
                Token::Op('+') => Sign::Plus,
                Token::Op('-') => Sign::Minus,
                _ => return self.primary(),
            };
            self.pos += 1;
            if self.is_op('+') || self.is_op('-') {
                return Err(malformed());
            }
            Ok(Node::Unary(sign, Box::new(self.primary()?)))
        })
    }

    fn sequence(&mut self, close: char) -> Result<Vec<Node>, LiteralError> {
        crate::exec::stack::deep(|| {
            let mut items = Vec::new();
            while !self.is_op(close) {
                items.push(self.expression()?);
                if self.is_op(',') {
                    self.pos += 1;
                } else if !self.is_op(close) {
                    return Err(syntax("invalid syntax"));
                }
            }
            self.pos += 1;
            Ok(items)
        })
    }

    fn primary(&mut self) -> Result<Node, LiteralError> {
        crate::exec::stack::deep(|| {
            let token = self.peek().clone();
            self.pos += 1;
            match token {
                Token::Int(int) => Ok(Node::Constant(Literal::Int(int))),
                Token::Float(value) => Ok(Node::Constant(Literal::Float(value))),
                Token::Imaginary(value) => Ok(Node::Constant(Literal::Complex(0.0, value))),
                Token::Ellipsis => Ok(Node::Constant(Literal::Ellipsis)),
                Token::Str { kind, text, bytes } => self.strings(kind, text, bytes),
                Token::Name(name) => self.name(&name),
                Token::Op('(') => {
                    if self.is_op(')') {
                        self.pos += 1;
                        return Ok(Node::Tuple(Vec::new()));
                    }
                    let inner = self.expressions()?;
                    self.expect(')')?;
                    Ok(inner)
                }
                Token::Op('[') => Ok(Node::List(self.sequence(']')?)),
                Token::Op('{') => {
                    if self.is_op('}') {
                        self.pos += 1;
                        return Ok(Node::Dict(Vec::new()));
                    }
                    let first = self.expression()?;
                    if self.is_op(':') {
                        self.pos += 1;
                        let mut pairs = vec![(first, self.expression()?)];
                        loop {
                            if self.is_op('}') {
                                self.pos += 1;
                                return Ok(Node::Dict(pairs));
                            }
                            self.expect(',')?;
                            if self.is_op('}') {
                                continue;
                            }
                            let key = self.expression()?;
                            self.expect(':')?;
                            pairs.push((key, self.expression()?));
                        }
                    }
                    let mut items = vec![first];
                    loop {
                        if self.is_op('}') {
                            self.pos += 1;
                            return Ok(Node::Set(items));
                        }
                        self.expect(',')?;
                        if self.is_op('}') {
                            continue;
                        }
                        items.push(self.expression()?);
                    }
                }
                _ => Err(syntax("invalid syntax")),
            }
        })
    }

    /// Adjacent string literals: one constant.
    fn strings(
        &mut self,
        kind: StrKind,
        text: PyStr,
        bytes: Vec<u8>,
    ) -> Result<Node, LiteralError> {
        let mut kinds = vec![kind];
        let mut text = text;
        let mut bytes = bytes;
        while let Token::Str {
            kind: next_kind,
            text: next_text,
            bytes: next_bytes,
        } = self.peek().clone()
        {
            self.pos += 1;
            kinds.push(next_kind);
            text.push_pystr(&next_text);
            bytes.extend_from_slice(&next_bytes);
        }
        let has_bytes = kinds.contains(&StrKind::Bytes);
        if has_bytes && kinds.iter().any(|kind| *kind != StrKind::Bytes) {
            return Err(syntax("cannot mix bytes and nonbytes literals"));
        }
        if kinds.contains(&StrKind::Formatted) {
            return Ok(Node::Other);
        }
        Ok(Node::Constant(if has_bytes {
            Literal::Bytes(bytes)
        } else {
            Literal::Str(text)
        }))
    }

    fn name(&mut self, name: &str) -> Result<Node, LiteralError> {
        let normalised = if name.is_ascii() {
            name.to_string()
        } else {
            match host::current().identifier(name) {
                Some(normalised) => {
                    if matches!(normalised.as_str(), "True" | "False" | "None") {
                        return Err(LiteralError {
                            kind: LiteralErrorKind::Value,
                            message: format!(
                                "identifier field can't represent '{normalised}' constant"
                            ),
                        });
                    }
                    normalised
                }
                None => return Err(syntax("invalid character in identifier")),
            }
        };
        match normalised.as_str() {
            "True" => Ok(Node::Constant(Literal::Bool(true))),
            "False" => Ok(Node::Constant(Literal::Bool(false))),
            "None" => Ok(Node::Constant(Literal::None)),
            "set" if self.is_op('(') && matches!(self.peek_at(1), Token::Op(')')) => {
                self.pos += 2;
                Ok(Node::EmptySetCall)
            }
            _ => Ok(Node::Other),
        }
    }
}

// --- literal_eval's walk ---------------------------------------------------------

fn convert_num(node: &Node) -> Result<Literal, LiteralError> {
    match node {
        Node::Constant(literal @ (Literal::Int(_) | Literal::Float(_) | Literal::Complex(..))) => {
            Ok(literal.clone())
        }
        _ => Err(malformed()),
    }
}

fn convert_signed_num(node: &Node) -> Result<Literal, LiteralError> {
    if let Node::Unary(sign, operand) = node {
        let value = convert_num(operand)?;
        return Ok(match sign {
            Sign::Plus => value,
            Sign::Minus => match value {
                Literal::Int(int) => Literal::Int(int.negated()),
                Literal::Float(float) => Literal::Float(-float),
                Literal::Complex(real, imag) => Literal::Complex(-real, -imag),
                other => other,
            },
        });
    }
    convert_num(node)
}

fn int_as_float(int: &Int) -> Result<f64, LiteralError> {
    int.to_f64().ok_or_else(|| LiteralError {
        kind: LiteralErrorKind::Overflow,
        message: "int too large to convert to float".to_string(),
    })
}

fn convert(node: &Node) -> Result<Literal, LiteralError> {
    crate::exec::stack::deep(|| {
        match node {
            Node::Constant(literal) => Ok(literal.clone()),
            Node::Tuple(items) => Ok(Literal::Tuple(
                items.iter().map(convert).collect::<Result<_, _>>()?,
            )),
            Node::List(items) => Ok(Literal::List(
                items.iter().map(convert).collect::<Result<_, _>>()?,
            )),
            Node::Set(items) => {
                for item in items {
                    to_key(&convert(item)?)?;
                }
                Ok(Literal::Set(items.len()))
            }
            Node::EmptySetCall => Ok(Literal::Set(0)),
            Node::Dict(pairs) => {
                let mut converted = IndexMap::with_capacity(pairs.len());
                for (key, value) in pairs {
                    let key = to_key(&convert(key)?)?;
                    converted.insert(key, convert(value)?);
                }
                Ok(Literal::Dict(converted))
            }
            Node::Binary(left, sign, right) => {
                let left_value = convert_signed_num(left)?;
                let right_value = convert_num(right)?;
                if let Literal::Complex(real, imag) = right_value {
                    let left_real = match &left_value {
                        Literal::Int(int) => Some(int_as_float(int)?),
                        Literal::Float(float) => Some(*float),
                        _ => None,
                    };
                    if let Some(left_real) = left_real {
                        // From 3.14 a real number has no imaginary part to add or
                        // subtract; before, it was the complex `left + 0j`.
                        let (left_imag, mixed) =
                            (0.0, host::python_at_least(MIXED_MODE_COMPLEX_MINOR));
                        return Ok(match (sign, mixed) {
                            (Sign::Plus, true) => Literal::Complex(left_real + real, imag),
                            (Sign::Minus, true) => Literal::Complex(left_real - real, -imag),
                            (Sign::Plus, false) => {
                                Literal::Complex(left_real + real, left_imag + imag)
                            }
                            (Sign::Minus, false) => {
                                Literal::Complex(left_real - real, left_imag - imag)
                            }
                        });
                    }
                }
                Err(malformed())
            }
            Node::Unary(..) | Node::Other => convert_signed_num(node),
        }
    })
}

/// The dictionary key of a value; a list, dict or set is unhashable.
fn to_key(literal: &Literal) -> Result<Key, LiteralError> {
    Ok(match literal {
        Literal::None => Key::None,
        Literal::Bool(value) => Key::Bool(*value),
        Literal::Int(int) => Key::Int(int.clone()),
        Literal::Float(value) => Key::Float(*value),
        Literal::Complex(real, imag) => Key::Complex(*real, *imag),
        Literal::Str(text) => Key::Str(text.clone()),
        Literal::Bytes(bytes) => Key::Bytes(bytes.clone()),
        Literal::Ellipsis => Key::Ellipsis,
        Literal::Tuple(items) => Key::Tuple(items.iter().map(to_key).collect::<Result<_, _>>()?),
        Literal::List(_) | Literal::Set(_) | Literal::Dict(_) => {
            let kind = match literal {
                Literal::List(_) => "list",
                Literal::Set(_) => "set",
                _ => "dict",
            };
            return Err(LiteralError {
                kind: LiteralErrorKind::Type,
                message: format!("cannot use '{kind}' as a dict key (unhashable type: '{kind}')"),
            });
        }
    })
}

/// `ast.literal_eval(source)`.
pub fn literal_eval(source: &[u8]) -> Result<Literal, LiteralError> {
    let mut start = 0;
    while start < source.len() && matches!(source[start], b' ' | b'\t') {
        start += 1;
    }
    let Ok(text) = std::str::from_utf8(&source[start..]) else {
        return Err(LiteralError {
            kind: LiteralErrorKind::Value,
            message: "surrogates not allowed".to_string(),
        });
    };
    if text.contains('\0') {
        return Err(syntax("source code string cannot contain null bytes"));
    }
    // Universal newlines, as the compiler reads a source string.
    let mut chars: Vec<char> = Vec::with_capacity(text.len());
    let mut iter = text.chars().peekable();
    while let Some(c) = iter.next() {
        if c == '\r' {
            if iter.peek() == Some(&'\n') {
                iter.next();
            }
            chars.push('\n');
        } else {
            chars.push(c);
        }
    }
    let mut tokenizer = Tokenizer {
        chars: &chars,
        pos: 0,
        line: 1,
        brackets: Vec::new(),
        at_line_start: true,
    };
    let mut tokens: Vec<(Token, usize)> = Vec::new();
    loop {
        let (token, line) = tokenizer.next()?;
        let end = matches!(token, Token::End);
        tokens.push((token, line));
        if end {
            break;
        }
    }
    let mut parser = Parser {
        tokens: &tokens,
        pos: 0,
    };
    if !parser.starts_expression() {
        return Err(syntax("invalid syntax"));
    }
    let node = parser.expressions()?;
    while matches!(parser.peek(), Token::Newline) {
        parser.pos += 1;
    }
    if !matches!(parser.peek(), Token::End) {
        return Err(syntax("invalid syntax"));
    }
    convert(&node)
}

/// `_normalise_literal`: tuples become lists, a kind JSON cannot hold
/// (set, bytes, complex, `Ellipsis`) anywhere in the value is refused
/// (`None`). Keys are kept as they are.
pub fn normalise(literal: Literal) -> Option<Value> {
    crate::exec::stack::deep(|| {
        Some(match literal {
            Literal::None => Value::None,
            Literal::Bool(value) => Value::Bool(value),
            Literal::Int(int) => Value::Int(int),
            Literal::Float(value) => Value::Float(value),
            Literal::Str(text) => Value::Str(text),
            Literal::Tuple(items) | Literal::List(items) => {
                Value::List(items.into_iter().map(normalise).collect::<Option<_>>()?)
            }
            Literal::Dict(pairs) => {
                let mut dict = Dict::new();
                for (key, value) in pairs {
                    let value = normalise(value)?;
                    dict.insert(key, value);
                }
                Value::Dict(dict)
            }
            Literal::Complex(..) | Literal::Bytes(_) | Literal::Ellipsis | Literal::Set(_) => {
                return None;
            }
        })
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn eval(source: &str) -> Result<Option<Value>, LiteralErrorKind> {
        literal_eval(source.as_bytes())
            .map(normalise)
            .map_err(|error| error.kind)
    }

    fn ok(source: &str) -> Value {
        match eval(source) {
            Ok(Some(value)) => value,
            other => panic!("{source:?} gave {other:?}"),
        }
    }

    #[test]
    fn python_literals_read_as_python_reads_them() {
        let value = ok("{'a': 1, \"b\": True, 'c': None, 'd': (1, 2.5), 'e': [-1, +2]}");
        assert_eq!(value.get("a"), Some(&Value::int(1)));
        assert_eq!(value.get("b"), Some(&Value::Bool(true)));
        assert_eq!(
            value.get("d"),
            Some(&Value::List(vec![Value::int(1), Value::Float(2.5)]))
        );
        assert_eq!(
            ok("[1_000, 0x_ff, 0o17, 0b1, 1e5, 1.e5, .5, 1.]")
                .as_list()
                .map(<[_]>::len),
            Some(8)
        );
        assert_eq!(
            ok("['a' 'b', u'c', R'\\n']"),
            Value::List(vec![Value::str("ab"), Value::str("c"), Value::str("\\n")])
        );
        assert_eq!(
            ok("[1], [2]"),
            Value::List(vec![
                Value::List(vec![Value::int(1)]),
                Value::List(vec![Value::int(2)])
            ])
        );
        assert_eq!(ok("['''a\r\nb''']"), Value::List(vec![Value::str("a\nb")]));
        assert_eq!(
            ok("[1, # c\n 2]"),
            Value::List(vec![Value::int(1), Value::int(2)])
        );
        assert_eq!(ok("\n[1]\n"), Value::List(vec![Value::int(1)]));
        assert_eq!(
            ok("['\\x41\\u0041\\U00000041\\101\\a\\v\\0']"),
            Value::List(vec![Value::str("AAAA\u{7}\u{b}\u{0}")])
        );
        assert_eq!(
            ok("[0123.5, 01e1]"),
            Value::List(vec![Value::Float(123.5), Value::Float(10.0)])
        );
    }

    #[test]
    fn keys_keep_their_python_kind() {
        let value = ok("{1: 2, True: 3, 1.0: 4, (1, 'x'): 5}");
        let dict = value.as_dict().expect("dict");
        assert_eq!(dict.len(), 2);
        assert!(matches!(
            dict.get_index(0),
            Some((Key::Int(_), Value::Int(Int::Small(4))))
        ));
        assert!(matches!(dict.get_index(1), Some((Key::Tuple(_), _))));
    }

    #[test]
    fn what_python_refuses_is_refused() {
        for (source, kind) in [
            ("[01]", LiteralErrorKind::Syntax),
            ("[1_]", LiteralErrorKind::Syntax),
            ("[b'a' 'b']", LiteralErrorKind::Syntax),
            ("[f'a']", LiteralErrorKind::Value),
            ("['a\nb']", LiteralErrorKind::Syntax),
            ("\n [1]", LiteralErrorKind::Syntax),
            ("[1]\n  ", LiteralErrorKind::Syntax),
            ("[1],\n[2]", LiteralErrorKind::Syntax),
            ("[1 + 2]", LiteralErrorKind::Value),
            ("[--1]", LiteralErrorKind::Value),
            ("[-True]", LiteralErrorKind::Value),
            ("{[1]: 2}", LiteralErrorKind::Type),
            ("[0b12]", LiteralErrorKind::Syntax),
            ("[1e]", LiteralErrorKind::Syntax),
            ("[Truex]", LiteralErrorKind::Value),
            ("['\\N{BULLET}']", LiteralErrorKind::Syntax),
            ("['\\U00110000']", LiteralErrorKind::Syntax),
            ("[1]\0", LiteralErrorKind::Syntax),
            ("[1 2]", LiteralErrorKind::Syntax),
            ("[,]", LiteralErrorKind::Syntax),
            ("[1;]", LiteralErrorKind::Syntax),
        ] {
            assert_eq!(eval(source).err(), Some(kind), "{source:?}");
        }
        assert_eq!(eval("{1, 2}"), Ok(None));
        assert_eq!(eval("[set()]"), Ok(None));
        assert_eq!(eval("[1 + 2j]"), Ok(None));
        assert_eq!(eval("{...: 1}").map(|value| value.is_some()), Ok(true));
    }

    #[test]
    fn brackets_nest_at_most_two_hundred_deep() {
        let deep = |depth: usize| format!("{}'a'{}", "[".repeat(depth), "]".repeat(depth));
        assert!(eval(&deep(200)).is_ok());
        assert_eq!(eval(&deep(201)).err(), Some(LiteralErrorKind::Syntax));
    }

    #[test]
    fn a_huge_integer_with_an_imaginary_part_overflows() {
        let source = format!("[{} + 1j]", "1".repeat(400));
        assert_eq!(eval(&source).err(), Some(LiteralErrorKind::Overflow));
    }
}
