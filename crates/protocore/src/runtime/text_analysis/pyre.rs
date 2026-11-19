// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A pattern written for Python's `re`, read as `re` reads it.
//!
//! The `regex` crate and `re` part at every place where either takes a
//! table from its own Unicode database or has a rule of its own: `\w`
//! (`str.isalnum()` or `_` for `re`, so `²` and `½` are word characters and
//! the combining marks of a decomposed `ё` are not; Alphabetic, marks and
//! connectors for the crate), `\b` and `\B` (made of `\w`), `\d` and `\s`
//! (`re`'s `\s` also has U+001C..U+001F), IGNORECASE (`re` folds through its
//! own lower-case table, so `i`, `I`, `İ` and `ı` match one another, and a
//! scoped `(?i:...)` or `(?-i:...)` folds only its group), `$` (before a
//! final newline too), `\Z`, a `{` that starts no repetition, a `[` inside a
//! class, the inline flags `a` and `x`, octal and `\u` escapes.
//!
//! [`translate`] rewrites the pattern so that nothing is left to the
//! crate's tables: each class is spelled out from the reference
//! interpreter's tables (`tables.rs`, `export/scripts/gen_text_tables.py`),
//! the case folding of each literal and class is spelled out from `re`'s,
//! the crate's own case-insensitive flag is never set, and `\b`, `\B` and
//! `$` become look-arounds. [`Regex`] runs the result with `fancy-regex`
//! (which hands every part without a look-around or a backreference to the
//! `regex` crate) and iterates as `re.finditer` does: an empty match right
//! after a match is one.
//!
//! What `re` takes and this does not read (`\N{...}`, the `L` flag, the `a`
//! flag together with IGNORECASE in a class) is an [`Error`], never a pattern
//! read another way.

use std::borrow::Cow;
use std::fmt;
use std::sync::OnceLock;

use super::tables;

/// The flags `re.compile` is given (`re.IGNORECASE`, `re.MULTILINE`,
/// `re.DOTALL`, `re.VERBOSE`, `re.ASCII`); the pattern's own inline flags
/// are read from it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Flags {
    /// `re.IGNORECASE`.
    pub ignorecase: bool,
    /// `re.MULTILINE`.
    pub multiline: bool,
    /// `re.DOTALL`.
    pub dotall: bool,
    /// `re.VERBOSE`.
    pub verbose: bool,
    /// `re.ASCII`.
    pub ascii: bool,
}

impl Flags {
    /// No flag.
    pub const NONE: Self = Self {
        ignorecase: false,
        multiline: false,
        dotall: false,
        verbose: false,
        ascii: false,
    };

    /// `re.IGNORECASE` when `ignorecase`, else none.
    pub const fn ignorecase(ignorecase: bool) -> Self {
        Self {
            ignorecase,
            ..Self::NONE
        }
    }

    /// The flags of `re.compile(pattern, flags)` for the integer `flags` of
    /// Python's `re` (`re.I` = 2, `re.M` = 8, `re.S` = 16, `re.X` = 64,
    /// `re.A` = 256; `re.U` = 32 changes nothing on a `str` pattern).
    pub const fn from_bits(bits: u32) -> Self {
        Self {
            ignorecase: bits & 2 != 0,
            multiline: bits & 8 != 0,
            dotall: bits & 16 != 0,
            verbose: bits & 64 != 0,
            ascii: bits & 256 != 0,
        }
    }
}

/// A pattern `re` refuses ([`Error::refused_by_re`]), or one this module
/// or the engine does not read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
    refused_by_re: bool,
}

impl Error {
    /// Whether `re.compile` refuses the pattern too (`re.error`): a syntax
    /// error of Python's grammar, rather than a construct `re` reads and
    /// this module does not.
    pub fn refused_by_re(&self) -> bool {
        self.refused_by_re
    }
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}

/// A syntax error of `re`'s grammar.
fn error(message: impl Into<String>) -> Error {
    Error {
        message: message.into(),
        refused_by_re: true,
    }
}

/// A construct `re` reads that is not read here.
fn unread(message: impl Into<String>) -> Error {
    Error {
        message: message.into(),
        refused_by_re: false,
    }
}

/// The flags in force in a group.
#[derive(Debug, Clone, Copy)]
struct Scope {
    i: bool,
    m: bool,
    s: bool,
    x: bool,
    a: bool,
}

/// A class's body (without the brackets) of the ranges of `table`.
fn class_body(table: &[(u32, u32)]) -> String {
    let mut out = String::with_capacity(table.len() * 20);
    for &(low, high) in table {
        push_code(&mut out, low);
        if high != low {
            out.push('-');
            push_code(&mut out, high);
        }
    }
    out
}

fn push_code(out: &mut String, code: u32) {
    use std::fmt::Write as _;
    let _ = write!(out, "\\x{{{code:X}}}");
}

fn push_char(out: &mut String, c: char) {
    push_code(out, c as u32);
}

/// How many interpreters the tables answer for.
const VERSIONS: usize = tables::VERSIONS.len();

/// `table` on CPython `3.<minor>` as a class body, built once per interpreter.
fn class_for(
    table: &super::RangeTable,
    bodies: &'static [OnceLock<String>; VERSIONS],
    minor: u32,
) -> &'static str {
    bodies[super::version_index(minor)].get_or_init(|| class_body(&table.ranges(minor)))
}

/// `re`'s `\w`, `\d`, `\s` on `str` of CPython `3.<minor>`, as class bodies.
fn word(minor: u32) -> &'static str {
    static BODIES: [OnceLock<String>; VERSIONS] = [const { OnceLock::new() }; VERSIONS];
    class_for(&tables::WORD, &BODIES, minor)
}

fn digit(minor: u32) -> &'static str {
    static BODIES: [OnceLock<String>; VERSIONS] = [const { OnceLock::new() }; VERSIONS];
    class_for(&tables::DIGIT, &BODIES, minor)
}

fn space(minor: u32) -> &'static str {
    static BODIES: [OnceLock<String>; VERSIONS] = [const { OnceLock::new() }; VERSIONS];
    class_for(&tables::SPACE, &BODIES, minor)
}

/// `re.ASCII`'s `\w`, `\d` and `\s` (`Py_ISALNUM`, `Py_ISDIGIT`, `Py_ISSPACE`).
const ASCII_WORD: &str = r"0-9A-Z_a-z";
const ASCII_DIGIT: &str = r"0-9";
const ASCII_SPACE: &str = r"\x{9}-\x{D}\x{20}";

/// What the literal `c` of an IGNORECASE pattern matches (itself among
/// them), where that is more than itself.
fn case_set(c: char, minor: u32) -> Option<&'static str> {
    tables::CASE.get(minor, c)
}

/// Every entry of `tables::CASE` on CPython `3.<minor>`, by code point,
/// built once per interpreter.
fn case_entries(minor: u32) -> &'static [(u32, &'static str)] {
    static ENTRIES: [OnceLock<Vec<(u32, &'static str)>>; VERSIONS] =
        [const { OnceLock::new() }; VERSIONS];
    ENTRIES[super::version_index(minor)].get_or_init(|| tables::CASE.entries(minor))
}

/// The class escapes, as a class (`[...]` or `[^...]`) in `scope`.
fn class_escape(kind: char, scope: Scope, minor: u32) -> Option<String> {
    let (body, negated) = match kind {
        'w' => (if scope.a { ASCII_WORD } else { word(minor) }, false),
        'W' => (if scope.a { ASCII_WORD } else { word(minor) }, true),
        'd' => (if scope.a { ASCII_DIGIT } else { digit(minor) }, false),
        'D' => (if scope.a { ASCII_DIGIT } else { digit(minor) }, true),
        's' => (if scope.a { ASCII_SPACE } else { space(minor) }, false),
        'S' => (if scope.a { ASCII_SPACE } else { space(minor) }, true),
        _ => return None,
    };
    Some(format!("[{}{body}]", if negated { "^" } else { "" }))
}

/// One member of a class of the pattern.
enum Item {
    Char(char),
    Range(char, char),
    /// A class escape or a crate property (`\p{..}`), as written for the crate.
    Nested(String),
}

struct Translator {
    chars: Vec<char>,
    at: usize,
    out: String,
    scope: Scope,
    stack: Vec<Scope>,
    /// Whether anything but leading global flag groups was read.
    begun: bool,
    /// The minor version of the interpreter whose `re` is read.
    minor: u32,
}

/// `pattern`, a pattern of Python's `re` compiled with `flags`, as
/// `fancy-regex` reads it to match what the `re` of the interpreter the text
/// analysis answers as ([`super::python_minor`]) matches.
pub fn translate(pattern: &str, flags: Flags) -> Result<String, Error> {
    translate_for(pattern, flags, super::python_minor())
}

/// [`translate`] as the `re` of CPython `3.<minor>` reads the pattern.
pub fn translate_for(pattern: &str, flags: Flags, minor: u32) -> Result<String, Error> {
    let mut t = Translator {
        chars: pattern.chars().collect(),
        at: 0,
        out: String::with_capacity(pattern.len() * 2),
        scope: Scope {
            i: flags.ignorecase,
            m: flags.multiline,
            s: flags.dotall,
            x: flags.verbose,
            a: flags.ascii,
        },
        stack: Vec::new(),
        begun: false,
        minor,
    };
    t.run()?;
    if !t.stack.is_empty() {
        return Err(error("missing ), unterminated subpattern"));
    }
    Ok(t.out)
}

impl Translator {
    fn peek(&self, ahead: usize) -> Option<char> {
        self.chars.get(self.at + ahead).copied()
    }

    fn run(&mut self) -> Result<(), Error> {
        while let Some(c) = self.peek(0) {
            if self.out.len() > MAX_TRANSLATED_BYTES {
                return Err(unread(format!(
                    "the pattern spells out to more than {MAX_TRANSLATED_BYTES} bytes of classes \
                     and case foldings; it is not read"
                )));
            }
            if self.scope.x {
                if c.is_whitespace() {
                    self.at += 1;
                    continue;
                }
                if c == '#' {
                    while let Some(c) = self.peek(0) {
                        self.at += 1;
                        if c == '\n' {
                            break;
                        }
                    }
                    continue;
                }
            }
            if c == '(' && self.peek(1) == Some('?') && self.global_flags()? {
                continue;
            }
            self.begun = true;
            match c {
                '\\' => self.read_escape()?,
                '[' => self.class()?,
                '(' => self.group()?,
                ')' => {
                    self.scope = self
                        .stack
                        .pop()
                        .ok_or_else(|| error("unbalanced parenthesis"))?;
                    self.out.push(')');
                    self.at += 1;
                }
                '.' => {
                    self.out
                        .push_str(if self.scope.s { r"[\s\S]" } else { r"[^\n]" });
                    self.at += 1;
                }
                '^' => {
                    self.out
                        .push_str(if self.scope.m { "(?m:^)" } else { r"\A" });
                    self.at += 1;
                }
                '$' => {
                    self.out
                        .push_str(if self.scope.m { "(?m:$)" } else { r"(?=\n?\z)" });
                    self.at += 1;
                }
                '{' => self.brace(),
                '}' => {
                    self.out.push_str(r"\}");
                    self.at += 1;
                }
                '|' | '*' | '+' | '?' => {
                    self.out.push(c);
                    self.at += 1;
                }
                _ => {
                    self.literal(c);
                    self.at += 1;
                }
            }
        }
        Ok(())
    }

    /// A `(?flags)` group at `at`: `true` when it was one (and read), at the
    /// start of the pattern as `re` requires.
    fn global_flags(&mut self) -> Result<bool, Error> {
        let mut end = self.at + 2;
        while self.chars.get(end).is_some_and(|c| c.is_ascii_alphabetic()) {
            end += 1;
        }
        if end == self.at + 2 || self.chars.get(end) != Some(&')') {
            return Ok(false);
        }
        if self.begun {
            return Err(error("global flags not at the start of the expression"));
        }
        let letters: Vec<char> = self.chars[self.at + 2..end].to_vec();
        for letter in letters {
            self.set_flag(letter, true)?;
        }
        self.at = end + 1;
        Ok(true)
    }

    fn set_flag(&mut self, letter: char, on: bool) -> Result<(), Error> {
        match letter {
            'i' => self.scope.i = on,
            'm' => self.scope.m = on,
            's' => self.scope.s = on,
            'x' => self.scope.x = on,
            'a' => self.scope.a = on,
            'u' => {}
            other => return Err(error(format!("unknown flag {other:?}"))),
        }
        Ok(())
    }

    fn group(&mut self) -> Result<(), Error> {
        self.stack.push(self.scope);
        if self.peek(1) != Some('?') {
            self.out.push('(');
            self.at += 1;
            return Ok(());
        }
        let rest: String = self.chars[self.at + 2..].iter().take(3).collect();
        let take = |t: &mut Self, header: &str, len: usize| {
            t.out.push_str(header);
            t.at += len;
        };
        match self.peek(2) {
            Some(':') => take(self, "(?:", 3),
            Some('=') => take(self, "(?=", 3),
            Some('!') => take(self, "(?!", 3),
            Some('>') => take(self, "(?>", 3),
            Some('<') if rest.starts_with("<=") => take(self, "(?<=", 4),
            Some('<') if rest.starts_with("<!") => take(self, "(?<!", 4),
            Some('#') => {
                self.stack.pop();
                while let Some(c) = self.peek(0) {
                    self.at += 1;
                    if c == ')' {
                        return Ok(());
                    }
                }
                return Err(error("missing ), unterminated comment"));
            }
            Some('P') if rest.starts_with("P<") => {
                let end = self.chars[self.at..]
                    .iter()
                    .position(|&c| c == '>')
                    .ok_or_else(|| error("missing >, unterminated name"))?;
                let header: String = self.chars[self.at..self.at + end + 1].iter().collect();
                take(self, &header, end + 1);
            }
            Some('P') if rest.starts_with("P=") => {
                self.stack.pop();
                let end = self.chars[self.at..]
                    .iter()
                    .position(|&c| c == ')')
                    .ok_or_else(|| error("missing ), unterminated name"))?;
                let name: String = self.chars[self.at + 4..self.at + end].iter().collect();
                let backref = format!("\\k<{name}>");
                self.backref(&backref);
                self.at += end + 1;
            }
            Some('(') => {
                let end = self.chars[self.at..]
                    .iter()
                    .position(|&c| c == ')')
                    .ok_or_else(|| error("missing ), unterminated name"))?;
                let header: String = self.chars[self.at..self.at + end + 1].iter().collect();
                take(self, &header, end + 1);
            }
            _ => {
                // Scoped flags: `(?flags-flags:...)`.
                let mut at = self.at + 2;
                let mut on = true;
                while let Some(&c) = self.chars.get(at) {
                    match c {
                        '-' if on => on = false,
                        ':' => break,
                        c if c.is_ascii_alphabetic() => {
                            if matches!(c, 'a' | 'u' | 'L') && !on {
                                return Err(error(format!(
                                    "bad inline flags: cannot turn off {c:?}"
                                )));
                            }
                            self.set_flag(c, on)?;
                        }
                        _ => return Err(error("unknown extension ?".to_string() + &c.to_string())),
                    }
                    at += 1;
                }
                if self.chars.get(at) != Some(&':') {
                    return Err(error("missing :"));
                }
                self.out.push_str("(?:");
                self.at = at + 1;
            }
        }
        Ok(())
    }

    fn backref(&mut self, backref: &str) {
        if self.scope.i {
            self.out.push_str("(?i:");
            self.out.push_str(backref);
            self.out.push(')');
        } else {
            self.out.push_str(backref);
        }
    }

    /// A literal character, folded as `re` folds it in an IGNORECASE scope.
    fn literal(&mut self, c: char) {
        if self.scope.i {
            let members: Cow<'_, str> = if self.scope.a {
                if c.is_ascii_alphabetic() {
                    Cow::Owned(
                        [c.to_ascii_lowercase(), c.to_ascii_uppercase()]
                            .iter()
                            .collect(),
                    )
                } else {
                    Cow::Owned(c.to_string())
                }
            } else {
                Cow::Borrowed(case_set(c, self.minor).unwrap_or(""))
            };
            if members.chars().count() > 1 {
                self.out.push('[');
                for member in members.chars() {
                    push_char(&mut self.out, member);
                }
                self.out.push(']');
                return;
            }
        }
        push_literal(&mut self.out, c);
    }

    /// `{` at `at`: a repetition when `re` reads one (`{m}`, `{m,}`,
    /// `{,n}`, `{m,n}`), else the character. As `re`'s parser, it reads
    /// only digits and one comma after the `{`, so a pattern of unclosed
    /// braces is read in time linear in its length.
    fn brace(&mut self) {
        let rest = &self.chars[self.at + 1..];
        let mut comma = None;
        let mut close = None;
        for (index, &c) in rest.iter().enumerate() {
            match c {
                '0'..='9' => {}
                ',' if comma.is_none() => comma = Some(index),
                '}' => {
                    close = Some(index);
                    break;
                }
                _ => break,
            }
        }
        if let Some(close) = close {
            let inner: String = rest[..close].iter().collect();
            let (low, high) = match comma {
                Some(at) => (&inner[..at], Some(&inner[at + 1..])),
                None => (inner.as_str(), None),
            };
            let valid = !(low.is_empty() && high.is_none());
            if valid {
                let low = if low.is_empty() { "0" } else { low };
                match high {
                    Some(high) => self.out.push_str(&format!("{{{low},{high}}}")),
                    None => self.out.push_str(&format!("{{{low}}}")),
                }
                self.at += close + 2;
                return;
            }
        }
        self.out.push_str(r"\{");
        self.at += 1;
    }

    fn read_escape(&mut self) -> Result<(), Error> {
        let Some(next) = self.peek(1) else {
            return Err(error("bad escape (end of pattern)"));
        };
        if let Some(class) = class_escape(next, self.scope, self.minor) {
            self.out.push_str(&class);
            self.at += 2;
            return Ok(());
        }
        match next {
            'b' | 'B' => {
                let body = if self.scope.a {
                    ASCII_WORD
                } else {
                    word(self.minor)
                };
                let w = format!("[{body}]");
                // `\b`: a word character on one side only (the ends of the
                // text are not word characters).
                if next == 'b' {
                    self.out
                        .push_str(&format!("(?:(?<={w})(?!{w})|(?<!{w})(?={w}))"));
                } else if self.minor >= 14 {
                    // `\B` (3.14 and later): an empty text too.
                    self.out
                        .push_str(&format!(r"(?:(?<={w})(?={w})|(?<!{w})(?!{w}))"));
                } else {
                    // `\B` (3.13 and earlier): never in an empty text.
                    self.out
                        .push_str(&format!(r"(?:(?<={w})(?={w})|(?<!{w})(?!{w})(?!\A\z))"));
                }
                self.at += 2;
            }
            'A' => {
                self.out.push_str(r"\A");
                self.at += 2;
            }
            'Z' | 'z' => {
                self.out.push_str(r"\z");
                self.at += 2;
            }
            'p' | 'P' => {
                let end = self.property_end();
                let raw: String = self.chars[self.at..end].iter().collect();
                self.out.push_str(&raw);
                self.at = end;
            }
            '1'..='9' => {
                if let Some(c) = self.octal() {
                    self.literal(c);
                } else {
                    let mut end = self.at + 2;
                    if self.chars.get(end).is_some_and(char::is_ascii_digit) {
                        end += 1;
                    }
                    let number: String = self.chars[self.at + 1..end].iter().collect();
                    self.backref(&format!("\\{number}"));
                    self.at = end;
                }
            }
            _ => {
                let c = self.char_escape()?;
                self.literal(c);
            }
        }
        Ok(())
    }

    /// Where a `\p{...}` / `\pL` escape at `at` ends.
    fn property_end(&self) -> usize {
        if self.chars.get(self.at + 2) == Some(&'{') {
            self.chars[self.at..]
                .iter()
                .position(|&c| c == '}')
                .map_or(self.chars.len(), |p| self.at + p + 1)
        } else {
            (self.at + 3).min(self.chars.len())
        }
    }

    /// Three octal digits after `\` (the first `0`-`3`): the character.
    fn octal(&mut self) -> Option<char> {
        let digits: String = self.chars[self.at + 1..].iter().take(3).collect();
        if digits.len() == 3 && digits.chars().all(|c| ('0'..='7').contains(&c)) {
            let code = u32::from_str_radix(&digits, 8).ok()?;
            if code <= 0o377 {
                self.at += 4;
                return char::from_u32(code);
            }
        }
        None
    }

    /// The character of the escape at `at` (`\n`, `\x41`, `\u0041`, `\0`,
    /// `\.`), past it.
    fn char_escape(&mut self) -> Result<char, Error> {
        let next = self
            .peek(1)
            .ok_or_else(|| error("bad escape (end of pattern)"))?;
        let hex = |t: &mut Self, len: usize| -> Result<char, Error> {
            let digits: String = t.chars[t.at + 2..].iter().take(len).collect();
            if digits.len() != len || !digits.chars().all(|c| c.is_ascii_hexdigit()) {
                return Err(error(format!("incomplete escape \\{next}{digits}")));
            }
            t.at += 2 + len;
            u32::from_str_radix(&digits, 16)
                .ok()
                .and_then(char::from_u32)
                .ok_or_else(|| error(format!("bad escape \\{next}{digits}")))
        };
        let simple = match next {
            'n' => Some('\n'),
            't' => Some('\t'),
            'r' => Some('\r'),
            'f' => Some('\x0c'),
            'v' => Some('\x0b'),
            'a' => Some('\x07'),
            _ => None,
        };
        if let Some(c) = simple {
            self.at += 2;
            return Ok(c);
        }
        match next {
            'x' if self.peek(2) == Some('{') => {
                // The crate's spelling, used by the crate's own patterns.
                let end = self.chars[self.at..]
                    .iter()
                    .position(|&c| c == '}')
                    .ok_or_else(|| error("incomplete escape \\x{"))?;
                let digits: String = self.chars[self.at + 3..self.at + end].iter().collect();
                self.at += end + 1;
                u32::from_str_radix(&digits, 16)
                    .ok()
                    .and_then(char::from_u32)
                    .ok_or_else(|| error(format!("bad escape \\x{{{digits}}}")))
            }
            'x' => hex(self, 2),
            'u' => hex(self, 4),
            'U' => hex(self, 8),
            '0' => {
                let digits: String = self.chars[self.at + 1..]
                    .iter()
                    .take(3)
                    .take_while(|c| ('0'..='7').contains(c))
                    .collect();
                self.at += 1 + digits.len();
                Ok(char::from_u32(u32::from_str_radix(&digits, 8).unwrap_or(0)).unwrap_or('\0'))
            }
            'N' => Err(unread("\\N{...} is not read by the native pattern reader")),
            c if c.is_ascii_alphanumeric() => Err(error(format!("bad escape \\{c}"))),
            c => {
                self.at += 2;
                Ok(c)
            }
        }
    }

    fn class(&mut self) -> Result<(), Error> {
        self.at += 1;
        let negated = self.peek(0) == Some('^');
        if negated {
            self.at += 1;
        }
        let mut items: Vec<Item> = Vec::new();
        let mut first = true;
        loop {
            let c = self
                .peek(0)
                .ok_or_else(|| error("unterminated character set"))?;
            if c == ']' && !first {
                self.at += 1;
                break;
            }
            first = false;
            let low = if c == '\\' {
                let next = self
                    .peek(1)
                    .ok_or_else(|| error("unterminated character set"))?;
                if let Some(class) = class_escape(next, self.scope, self.minor) {
                    items.push(Item::Nested(class));
                    self.at += 2;
                    continue;
                }
                match next {
                    'b' => {
                        self.at += 2;
                        '\x08'
                    }
                    'p' | 'P' => {
                        let end = self.property_end();
                        items.push(Item::Nested(self.chars[self.at..end].iter().collect()));
                        self.at = end;
                        continue;
                    }
                    '1'..='7' => self
                        .octal()
                        .ok_or_else(|| error(format!("bad escape \\{next}")))?,
                    _ => self.char_escape()?,
                }
            } else {
                self.at += 1;
                c
            };
            if self.peek(0) == Some('-') && self.peek(1).is_some_and(|c| c != ']') {
                self.at += 1;
                let high = if self.peek(0) == Some('\\') {
                    let next = self.peek(1).unwrap_or('\\');
                    if class_escape(next, self.scope, self.minor).is_some() {
                        return Err(error(format!("bad character range {low}-\\{next}")));
                    }
                    self.char_escape()?
                } else {
                    let high = self.peek(0).unwrap_or(']');
                    self.at += 1;
                    high
                };
                if high < low {
                    return Err(error(format!("bad character range {low}-{high}")));
                }
                items.push(Item::Range(low, high));
            } else {
                items.push(Item::Char(low));
            }
        }
        self.begun = true;
        let mut out = String::from("[");
        if negated {
            out.push('^');
        }
        let mut folded: Vec<char> = Vec::new();
        for item in &items {
            match *item {
                Item::Char(c) => {
                    push_char(&mut out, c);
                    if self.scope.i {
                        self.fold_into(&mut folded, c, c);
                    }
                }
                Item::Range(low, high) => {
                    push_char(&mut out, low);
                    out.push('-');
                    push_char(&mut out, high);
                    if self.scope.i {
                        self.fold_into(&mut folded, low, high);
                    }
                }
                Item::Nested(ref nested) => out.push_str(nested),
            }
        }
        for c in folded {
            push_char(&mut out, c);
        }
        out.push(']');
        self.out.push_str(&out);
        Ok(())
    }

    /// Every character a member `low..=high` of a class folds to under
    /// IGNORECASE, into `folded`.
    fn fold_into(&self, folded: &mut Vec<char>, low: char, high: char) {
        if self.scope.a {
            for c in low..=high {
                if c.is_ascii_alphabetic() {
                    folded.push(c.to_ascii_lowercase());
                    folded.push(c.to_ascii_uppercase());
                }
                if !c.is_ascii() {
                    break;
                }
            }
            return;
        }
        let entries = case_entries(self.minor);
        let start = entries.partition_point(|&(code, _)| code < low as u32);
        for &(code, members) in &entries[start..] {
            if code > high as u32 {
                break;
            }
            folded.extend(members.chars());
        }
    }
}

/// `c` as a literal of the crate's syntax.
fn push_literal(out: &mut String, c: char) {
    if c.is_ascii_alphanumeric() || c == '_' || c == ' ' {
        out.push(c);
    } else if c.is_ascii() || c.is_control() || c.is_whitespace() {
        push_char(out, c);
    } else {
        out.push(c);
    }
}

/// The most bytes a translation may spell out (classes and case foldings are
/// written out from the tables, a `\w` in a few kilobytes): past it the
/// pattern is not read ([`Error`], not `refused_by_re`), before the engine
/// is asked to compile it. Every pattern of the reference spells out to
/// less than 64 KiB.
pub const MAX_TRANSLATED_BYTES: usize = 16 << 20;

/// The backtracking steps one search may take in the engine's virtual
/// machine (`fancy-regex`), which runs every part with a look-around or a
/// backreference, `\b` and `$` included: [`STEPS_PER_BYTE`] for each byte
/// of the text, and never fewer than this. A search linear in the text
/// (`\bREADME\b`) takes a few steps a byte, so it is always read to the
/// end; one that backtracks without end on a short text (a nested
/// repetition) gives up within a fraction of a second. The crate's default
/// (10^6 steps whatever the text) gave up on a text of 600 000 characters,
/// and a give-up read as no match.
///
/// Python's `re` has no such limit; a search past it is a
/// [`MatchError`], never an answer.
pub const BACKTRACK_LIMIT: usize = 1 << 21;

/// The steps a search may take for each byte of its text, past
/// [`BACKTRACK_LIMIT`].
pub const STEPS_PER_BYTE: usize = 16;

/// How many engines of growing budget a pattern may hold: each eight times
/// the one before, from [`BACKTRACK_LIMIT`] (the last reads texts of
/// hundreds of MiB). The engine for a budget is compiled when a text first
/// needs it.
const BUDGET_TIERS: usize = 5;

/// The budget of tier `tier`.
const fn tier_limit(tier: usize) -> usize {
    BACKTRACK_LIMIT << (3 * tier)
}

/// The tier whose budget covers [`STEPS_PER_BYTE`] steps for each byte of a
/// text of `len` bytes, or the last.
fn tier_for(len: usize) -> usize {
    let needed = len.saturating_mul(STEPS_PER_BYTE);
    (0..BUDGET_TIERS)
        .find(|&tier| tier_limit(tier) >= needed)
        .unwrap_or(BUDGET_TIERS - 1)
}

/// A search the engine gave up on (its backtracking limit, [`BACKTRACK_LIMIT`]),
/// where Python's `re` would have kept going and answered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MatchError {
    pattern: String,
    text_bytes: usize,
    cause: String,
}

impl fmt::Display for MatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "the pattern {:?} gave up on a text of {} bytes ({}); Python's re would have \
             answered, so no answer is made up",
            self.pattern, self.text_bytes, self.cause
        )
    }
}

impl std::error::Error for MatchError {}

/// A compiled pattern of Python's `re`.
#[derive(Debug, Clone)]
pub struct Regex {
    /// The engine of the smallest budget.
    engine: fancy_regex::Regex,
    /// The engines of the larger budgets, compiled when first needed (from
    /// the pattern again: its translation is not kept, a few KiB a pattern).
    larger: [OnceLock<Option<fancy_regex::Regex>>; BUDGET_TIERS - 1],
    flags: Flags,
    /// The interpreter whose `re` it was compiled as.
    minor: u32,
    source: String,
}

/// A match: its byte span in the text.
pub type Match<'t> = fancy_regex::Match<'t>;
/// The groups of a match.
pub type Captures<'t> = fancy_regex::Captures<'t, str>;

/// `re.compile(pattern)` (case-insensitive with `ignorecase`).
pub fn compile(pattern: &str, ignorecase: bool) -> Result<Regex, Error> {
    compile_with(pattern, Flags::ignorecase(ignorecase))
}

/// `re.compile(pattern, flags)`, as the `re` of the interpreter the text
/// analysis answers as ([`super::python_minor`]) when it is called.
pub fn compile_with(pattern: &str, flags: Flags) -> Result<Regex, Error> {
    compile_for(pattern, flags, super::python_minor())
}

/// `re.compile(pattern, flags)` on CPython `3.<minor>`.
pub fn compile_for(pattern: &str, flags: Flags, minor: u32) -> Result<Regex, Error> {
    let translated = translate_for(pattern, flags, minor)?;
    let engine = fancy_regex::RegexBuilder::new(&translated)
        .backtrack_limit(tier_limit(0))
        .build()
        .map_err(|e| unread(e.to_string()))?;
    Ok(Regex {
        engine,
        larger: Default::default(),
        flags,
        minor,
        source: pattern.to_string(),
    })
}

impl Regex {
    /// The pattern as `re` was given it.
    pub fn as_str(&self) -> &str {
        &self.source
    }

    /// The engine whose budget covers a search of `text`. One that cannot
    /// be built at that budget (the pattern compiled at the smallest) is a
    /// [`MatchError`]: a search with a smaller budget than the text's would
    /// give up sooner than the budget promises.
    fn engine_for(&self, text: &str) -> Result<&fancy_regex::Regex, MatchError> {
        match tier_for(text.len()) {
            0 => Ok(&self.engine),
            tier => self.larger[tier - 1]
                .get_or_init(|| {
                    translate_for(&self.source, self.flags, self.minor)
                        .ok()
                        .and_then(|translated| {
                            fancy_regex::RegexBuilder::new(&translated)
                                .backtrack_limit(tier_limit(tier))
                                .build()
                                .ok()
                        })
                })
                .as_ref()
                .ok_or_else(|| MatchError {
                    pattern: self.source.clone(),
                    text_bytes: text.len(),
                    cause: format!(
                        "the engine with the budget of {} steps for this text could not be built",
                        tier_limit(tier)
                    ),
                }),
        }
    }

    fn gave_up(&self, text: &str, error: &fancy_regex::Error) -> MatchError {
        MatchError {
            pattern: self.source.clone(),
            text_bytes: text.len(),
            cause: error.to_string(),
        }
    }

    /// What a search the engine gave up on answers to a caller that cannot
    /// take an error: the crate's own patterns, each linear in the text
    /// (searched within [`BACKTRACK_LIMIT`] on any text the engine holds).
    /// Should it happen it is said, with an ERROR naming the pattern, and
    /// read as no match.
    fn said(&self, error: MatchError) {
        tracing::error!(
            target: "protocore.runtime.text_analysis",
            "{error}; read as no match"
        );
    }

    /// `pattern.search(text) is not None`, or the [`MatchError`] of a
    /// search the engine gave up on.
    pub fn try_is_match(&self, text: &str) -> Result<bool, MatchError> {
        self.engine_for(text)?
            .is_match(text)
            .map_err(|e| self.gave_up(text, &e))
    }

    /// `pattern.search(text)`, or the [`MatchError`].
    pub fn try_find<'t>(&self, text: &'t str) -> Result<Option<Match<'t>>, MatchError> {
        self.engine_for(text)?
            .find(text)
            .map_err(|e| self.gave_up(text, &e))
    }

    /// `pattern.search(text)` with its groups, or the [`MatchError`].
    pub fn try_captures<'t>(&self, text: &'t str) -> Result<Option<Captures<'t>>, MatchError> {
        self.engine_for(text)?
            .captures(text)
            .map_err(|e| self.gave_up(text, &e))
    }

    /// `pattern.finditer(text)`, spans and groups, or the [`MatchError`].
    pub fn try_captures_iter<'t>(&self, text: &'t str) -> Result<Vec<Captures<'t>>, MatchError> {
        let engine = self.engine_for(text)?;
        let mut found = Vec::new();
        let mut at = 0;
        while at <= text.len() {
            let Some(caps) = engine
                .captures_from_pos(text, at)
                .map_err(|e| self.gave_up(text, &e))?
            else {
                break;
            };
            let whole = caps.get(0).expect("group 0");
            at = next_start(text, whole.start(), whole.end());
            found.push(caps);
        }
        Ok(found)
    }

    /// `pattern.finditer(text)`: after a match, the next is searched for
    /// where it ended, an empty one there included; after an empty match,
    /// one character on. Or the [`MatchError`].
    pub fn try_find_iter<'t>(&self, text: &'t str) -> Result<Vec<Match<'t>>, MatchError> {
        let engine = self.engine_for(text)?;
        let mut found = Vec::new();
        let mut at = 0;
        while at <= text.len() {
            let Some(hit) = engine
                .find_from_pos(text, at)
                .map_err(|e| self.gave_up(text, &e))?
            else {
                break;
            };
            at = next_start(text, hit.start(), hit.end());
            found.push(hit);
        }
        Ok(found)
    }

    /// `pattern.sub(lambda _: replacement, text)`: every match replaced by
    /// `replacement` as it is, or the [`MatchError`] (nothing replaced).
    pub fn try_replace_all<'t>(
        &self,
        text: &'t str,
        replacement: &str,
    ) -> Result<Cow<'t, str>, MatchError> {
        let hits = self.try_find_iter(text)?;
        if hits.is_empty() {
            return Ok(Cow::Borrowed(text));
        }
        let mut out = String::with_capacity(text.len());
        let mut last = 0;
        for hit in hits {
            out.push_str(&text[last..hit.start()]);
            out.push_str(replacement);
            last = hit.end();
        }
        out.push_str(&text[last..]);
        Ok(Cow::Owned(out))
    }

    /// [`try_is_match`](Self::try_is_match) for the crate's own patterns
    /// (see [`said`](Self::said)).
    pub fn is_match(&self, text: &str) -> bool {
        self.try_is_match(text).unwrap_or_else(|e| {
            self.said(e);
            false
        })
    }

    /// [`try_find`](Self::try_find) for the crate's own patterns.
    pub fn find<'t>(&self, text: &'t str) -> Option<Match<'t>> {
        self.try_find(text).unwrap_or_else(|e| {
            self.said(e);
            None
        })
    }

    /// [`try_captures`](Self::try_captures) for the crate's own patterns.
    pub fn captures<'t>(&self, text: &'t str) -> Option<Captures<'t>> {
        self.try_captures(text).unwrap_or_else(|e| {
            self.said(e);
            None
        })
    }

    /// [`try_captures_iter`](Self::try_captures_iter) for the crate's own
    /// patterns: no match at all when the search gave up.
    pub fn captures_iter<'t>(&self, text: &'t str) -> Vec<Captures<'t>> {
        self.try_captures_iter(text).unwrap_or_else(|e| {
            self.said(e);
            Vec::new()
        })
    }

    /// [`try_find_iter`](Self::try_find_iter) for the crate's own patterns:
    /// no match at all when the search gave up.
    pub fn find_iter<'t>(&self, text: &'t str) -> Vec<Match<'t>> {
        self.try_find_iter(text).unwrap_or_else(|e| {
            self.said(e);
            Vec::new()
        })
    }

    /// [`try_replace_all`](Self::try_replace_all) for the crate's own
    /// patterns: the text unchanged when the search gave up.
    pub fn replace_all<'t>(&self, text: &'t str, replacement: &str) -> Cow<'t, str> {
        self.try_replace_all(text, replacement).unwrap_or_else(|e| {
            self.said(e);
            Cow::Borrowed(text)
        })
    }
}

/// Where `re.finditer` looks for the match after one at `start..end`.
fn next_start(text: &str, start: usize, end: usize) -> usize {
    if end > start {
        end
    } else {
        end + text[end..].chars().next().map_or(1, char::len_utf8)
    }
}
