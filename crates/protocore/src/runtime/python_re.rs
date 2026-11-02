// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! A Python `re` pattern, read the way `re.compile` reads it and rewritten for
//! `fancy_regex`.
//!
//! The reader follows the parser of Python 3.12's `re` step by step: what it
//! refuses is refused here, with the same rules for escapes, classes and their
//! ranges, repeats, groups and their references, inline flags, conditionals,
//! and look-behind, which must have a fixed width. What it accepts is written
//! out in a form `fancy_regex` reads the same way: every literal as `\x{…}`, so
//! no character carries a meaning there that it lacks in `re`; `$` as the
//! `re` anchor it is (before one final newline, or before any newline under
//! `m`); `\Z` as `\z`; a possessive repeat as an atomic group; verbose
//! whitespace and comments dropped; `\d`, `\s`, `\w` and the word
//! boundaries under the flag `a` as their ASCII classes. A pattern `re` reads
//! but nothing here can say the same thing about — case-insensitive matching
//! under `a`, which folds within ASCII alone — is reported as unsupported
//! rather than guessed at.
//!
//! What is known to differ: `\N{…}` takes its names from the Unicode tables of
//! `unicode_names2`, which may know characters newer than Python 3.12's
//! Unicode 15.0, and a loose spelling of a name alias is accepted; `\w`, `\s`
//! and case-insensitive matching follow the Unicode properties of the regex
//! engine, which differ from Python's on a few characters outside ASCII; and a
//! repeat count past `re`'s limit, which `re` answers with `OverflowError`
//! rather than `re.error`, is refused.

use std::collections::HashMap;

/// A pattern as [`translate`] reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Translated {
    /// `re.compile` raises.
    Refused,
    /// `re` reads it, but there is no rewriting that keeps its meaning.
    Unsupported,
    /// The pattern, rewritten for `fancy_regex`.
    Pattern(String),
}

/// `re`'s unbounded repeat, and the bound every count must stay below.
const MAXREPEAT: u128 = 4_294_967_295;
/// The most groups a pattern may open.
const MAXGROUPS: usize = 1_073_741_823;
/// The cap on a computed width.
const MAXWIDTH: u128 = 1 << 64;
/// The widest look-behind the compiler can encode.
const MAXCODE: u128 = (1 << 32) - 1;
/// Every inline flag `re` knows.
const FLAGS: &str = "iLmsxatu";

/// Read a hook's `pattern` as the reference reads it:
/// `re.compile(f"^(?:{pattern})$")`.
///
/// The wrapper is read together with the pattern, as `re` reads it, so a
/// pattern that closes the wrapper's group early is read the same way, and a
/// global flag group such as `(?i)` is never at the start where `re` allows
/// one. The rewritten pattern still has to be matched from the start of the
/// name, as `re.match` does.
pub(crate) fn translate(pattern: &str) -> Translated {
    let chars: Vec<char> = format!("^(?:{pattern})$").chars().collect();
    let mut reader = Reader {
        chars: &chars,
        pos: 0,
        group_widths: vec![Some(Width::ZERO)],
        names: HashMap::new(),
        lookbehind_groups: None,
        conditional_refs: Vec::new(),
        unsupported: false,
    };
    let read = reader.sub(Mode::default());
    let Ok((out, _)) = read else {
        return Translated::Refused;
    };
    if reader.pos < chars.len() {
        // An unbalanced `)`.
        return Translated::Refused;
    }
    let groups = reader.group_widths.len();
    if reader.conditional_refs.iter().any(|group| *group >= groups) {
        return Translated::Refused;
    }
    if reader.unsupported {
        return Translated::Unsupported;
    }
    Translated::Pattern(out)
}

/// `re.compile` raised.
struct Refused;

type Read<T> = Result<T, Refused>;

/// The least and most characters a piece of pattern can match.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Width {
    lo: u128,
    hi: u128,
}

impl Width {
    const ZERO: Width = Width { lo: 0, hi: 0 };
    const ONE: Width = Width { lo: 1, hi: 1 };

    fn then(self, next: Width) -> Width {
        Width {
            lo: self.lo.saturating_add(next.lo).min(MAXWIDTH),
            hi: self.hi.saturating_add(next.hi).min(MAXWIDTH),
        }
    }
}

/// The flags that change how the reader itself reads.
#[derive(Debug, Clone, Copy, Default)]
struct Mode {
    verbose: bool,
    multiline: bool,
    ignore_case: bool,
    /// The flag `a`: `\d`, `\s`, `\w` and the word boundaries are ASCII-only.
    ascii: bool,
}

/// What the last item of a sequence was, which decides whether it repeats.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    /// An anchor: `^`, `$`, `\A`, `\Z`, `\b`, `\B`. Nothing to repeat.
    At,
    /// Already a repeat: repeating it again is a multiple repeat.
    Repeat,
    Other,
}

struct Item {
    kind: Kind,
    /// Where the item starts in the sequence's output.
    start: usize,
    width: Width,
}

/// One member of a character class.
#[derive(Clone, Copy)]
enum Member {
    Char(char),
    /// `\d`, `\s`, `\w` or a negation: written as it is, never a range end.
    Set(char),
}

struct Reader<'a> {
    chars: &'a [char],
    pos: usize,
    /// Group 0 and every group opened so far; `None` while a group is open.
    group_widths: Vec<Option<Width>>,
    names: HashMap<String, usize>,
    lookbehind_groups: Option<usize>,
    conditional_refs: Vec<usize>,
    unsupported: bool,
}

/// The members of `\d`, `\s` or `\w` as `re` reads them, as a class body.
///
/// Under the flag `a` they are the ASCII classes. Otherwise `\d` is a decimal
/// digit as it is here; `\s` is what `str.isspace` accepts, which adds the
/// four separators `\x1c`–`\x1f` to the Unicode white space the engine knows;
/// and `\w` is what `str.isalnum` accepts and `_` — letters and numbers, not
/// the marks and joiners the engine counts as word characters.
fn set_body(name: char, ascii: bool) -> String {
    let ranges = |ranges: &[(u32, u32)]| -> String {
        ranges
            .iter()
            .map(|(lo, hi)| format!("\\x{{{lo:x}}}-\\x{{{hi:x}}}"))
            .collect()
    };
    match (name.to_ascii_lowercase(), ascii) {
        ('d', true) => ranges(&[(0x30, 0x39)]),
        ('s', true) => ranges(&[(0x09, 0x0d), (0x20, 0x20)]),
        (_, true) => ranges(&[(0x30, 0x39), (0x41, 0x5a), (0x5f, 0x5f), (0x61, 0x7a)]),
        ('d', false) => r"\d".to_string(),
        ('s', false) => format!(r"\s{}", ranges(&[(0x1c, 0x1f)])),
        _ => r"\p{L}\p{N}\x{5f}".to_string(),
    }
}

/// `\d`, `\s`, `\w` or a negation as a class of its own.
fn set_class(name: char, ascii: bool) -> String {
    let body = set_body(name, ascii);
    if name.is_ascii_uppercase() {
        format!("[^{body}]")
    } else {
        format!("[{body}]")
    }
}

/// The same set as a member of an enclosing class; a negation nests.
fn set_member(name: char, ascii: bool) -> String {
    if name.is_ascii_uppercase() {
        set_class(name, ascii)
    } else {
        set_body(name, ascii)
    }
}

/// The letters `re` folds together under `i` where Unicode case folding does
/// not: `I`, `i`, the dotted capital `İ` and the dotless small `ı`.
const DOTTED_I: [char; 4] = ['I', 'i', '\u{130}', '\u{131}'];

/// A literal under the mode in force: under `i`, one of [`DOTTED_I`] stands
/// for all four.
fn literal_in(mode: Mode, ch: char) -> String {
    if mode.ignore_case && DOTTED_I.contains(&ch) {
        format!(
            "[{}]",
            DOTTED_I.iter().map(|c| literal(*c)).collect::<String>()
        )
    } else {
        literal(ch)
    }
}

/// A literal, written so that no engine reads anything into it.
fn literal(ch: char) -> String {
    if ch.is_ascii_alphanumeric() {
        ch.to_string()
    } else {
        format!("\\x{{{:x}}}", ch as u32)
    }
}

impl Reader<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn take(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.pos += 1;
        Some(ch)
    }

    fn take_if(&mut self, wanted: char) -> bool {
        if self.peek() == Some(wanted) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    /// One token the way `re`'s tokenizer hands them out: a backslash and the
    /// character after it count as one, and a backslash at the end is an error.
    fn take_token(&mut self) -> Read<Option<(char, Option<char>)>> {
        let Some(ch) = self.take() else {
            return Ok(None);
        };
        if ch != '\\' {
            return Ok(Some((ch, None)));
        }
        let escaped = self.take().ok_or(Refused)?;
        Ok(Some((ch, Some(escaped))))
    }

    /// Characters up to `terminator`, which must come and must not come first.
    fn until(&mut self, terminator: char) -> Read<String> {
        let mut out = String::new();
        loop {
            let (ch, escaped) = self.take_token()?.ok_or(Refused)?;
            if ch == terminator && escaped.is_none() {
                if out.is_empty() {
                    return Err(Refused);
                }
                return Ok(out);
            }
            out.push(ch);
            if let Some(escaped) = escaped {
                out.push(escaped);
            }
        }
    }

    /// Up to `count` characters from `allowed`.
    fn take_while_in(&mut self, count: usize, allowed: fn(char) -> bool) -> String {
        let mut out = String::new();
        while out.chars().count() < count {
            match self.peek() {
                Some(ch) if allowed(ch) => {
                    out.push(ch);
                    self.pos += 1;
                }
                _ => break,
            }
        }
        out
    }

    fn group_closed(&self, group: usize) -> bool {
        matches!(self.group_widths.get(group), Some(Some(_)))
    }

    fn check_lookbehind_group(&self, group: usize) -> Read<()> {
        if let Some(first_inside) = self.lookbehind_groups
            && (!self.group_closed(group) || group >= first_inside)
        {
            return Err(Refused);
        }
        Ok(())
    }

    /// Alternatives: `a|b|c`.
    fn sub(&mut self, mode: Mode) -> Read<(String, Width)> {
        let mut out = String::new();
        let mut width: Option<Width> = None;
        loop {
            let (branch, branch_width) = self.sequence(mode)?;
            out.push_str(&branch);
            width = Some(match width {
                None => branch_width,
                Some(so_far) => Width {
                    lo: so_far.lo.min(branch_width.lo),
                    hi: so_far.hi.max(branch_width.hi),
                },
            });
            if !self.take_if('|') {
                break;
            }
            out.push('|');
        }
        Ok((out, width.unwrap_or(Width::ZERO)))
    }

    /// One alternative, up to the next `|` or `)`.
    fn sequence(&mut self, mode: Mode) -> Read<(String, Width)> {
        let mut out = String::new();
        let mut last: Option<Item> = None;
        let mut width = Width::ZERO;
        let push =
            |out: &mut String, last: &mut Option<Item>, width: &mut Width, kind, text: &str, w| {
                if let Some(item) = last.take() {
                    *width = width.then(item.width);
                }
                *last = Some(Item {
                    kind,
                    start: out.len(),
                    width: w,
                });
                out.push_str(text);
            };
        while let Some(this) = self.peek() {
            if this == '|' || this == ')' {
                break;
            }
            self.pos += 1;
            if mode.verbose {
                if " \t\n\r\x0b\x0c".contains(this) {
                    continue;
                }
                if this == '#' {
                    while let Some((ch, escaped)) = self.take_token()? {
                        if ch == '\n' && escaped.is_none() {
                            break;
                        }
                    }
                    continue;
                }
            }
            match this {
                '\\' => {
                    let (kind, text, w) = self.escape(mode)?;
                    push(&mut out, &mut last, &mut width, kind, &text, w);
                }
                '[' => {
                    let text = self.class(mode)?;
                    push(
                        &mut out,
                        &mut last,
                        &mut width,
                        Kind::Other,
                        &text,
                        Width::ONE,
                    );
                }
                '*' | '+' | '?' | '{' => {
                    let Some((min, max, quantifier)) = self.quantifier(this)? else {
                        push(
                            &mut out,
                            &mut last,
                            &mut width,
                            Kind::Other,
                            &literal('{'),
                            Width::ONE,
                        );
                        continue;
                    };
                    let Some(item) = last.as_mut() else {
                        return Err(Refused);
                    };
                    match item.kind {
                        Kind::At => return Err(Refused),
                        Kind::Repeat => return Err(Refused),
                        Kind::Other => {}
                    }
                    let repeated = out.split_off(item.start);
                    let lazy = self.take_if('?');
                    let possessive = !lazy && self.take_if('+');
                    if item.width.hi == 0 {
                        // A repeat of something that matches no characters is
                        // that thing once, or nothing at all when it may be
                        // skipped: the engine here refuses to repeat it.
                        if min > 0 {
                            out.push_str(&format!("(?:{repeated})"));
                        }
                    } else {
                        let body = format!("(?:{repeated}){quantifier}");
                        if lazy {
                            out.push_str(&body);
                            out.push('?');
                        } else if possessive {
                            out.push_str(&format!("(?>{body})"));
                        } else {
                            out.push_str(&body);
                        }
                    }
                    let inner = item.width;
                    let hi = if max == MAXREPEAT && inner.hi > 0 {
                        MAXWIDTH
                    } else {
                        inner.hi.saturating_mul(max).min(MAXWIDTH)
                    };
                    item.width = Width {
                        lo: inner.lo.saturating_mul(min).min(MAXWIDTH),
                        hi,
                    };
                    item.kind = Kind::Repeat;
                }
                '.' => push(
                    &mut out,
                    &mut last,
                    &mut width,
                    Kind::Other,
                    ".",
                    Width::ONE,
                ),
                '(' => {
                    if let Some((text, w)) = self.group(mode)? {
                        push(&mut out, &mut last, &mut width, Kind::Other, &text, w);
                    }
                }
                '^' => push(&mut out, &mut last, &mut width, Kind::At, "^", Width::ZERO),
                '$' => {
                    let text = if mode.multiline { "$" } else { r"(?=\n?\z)" };
                    push(&mut out, &mut last, &mut width, Kind::At, text, Width::ZERO);
                }
                other => {
                    let text = literal_in(mode, other);
                    push(
                        &mut out,
                        &mut last,
                        &mut width,
                        Kind::Other,
                        &text,
                        Width::ONE,
                    )
                }
            }
        }
        if let Some(item) = last {
            width = width.then(item.width);
        }
        Ok((out, width))
    }

    /// The bounds of a repeat that starts with `this`, and how it is written
    /// here; `None` for a `{` that is a plain character.
    fn quantifier(&mut self, this: char) -> Read<Option<(u128, u128, String)>> {
        let (min, max) = match this {
            '?' => (0, 1),
            '*' => (0, MAXREPEAT),
            '+' => (1, MAXREPEAT),
            _ => {
                let here = self.pos;
                if self.peek() == Some('}') {
                    return Ok(None);
                }
                let lo = self.take_while_in(usize::MAX, |c| c.is_ascii_digit());
                let hi = if self.take_if(',') {
                    Some(self.take_while_in(usize::MAX, |c| c.is_ascii_digit()))
                } else {
                    None
                };
                if !self.take_if('}') {
                    self.pos = here;
                    return Ok(None);
                }
                let count = |digits: &str| -> Read<u128> {
                    // More digits than any count can have is past the limit.
                    let value = digits.parse::<u128>().unwrap_or(u128::MAX);
                    if value >= MAXREPEAT {
                        return Err(Refused);
                    }
                    Ok(value)
                };
                let min = if lo.is_empty() { 0 } else { count(&lo)? };
                let max = match &hi {
                    None => min,
                    Some(hi) if hi.is_empty() => MAXREPEAT,
                    Some(hi) => count(hi)?,
                };
                if max < min {
                    return Err(Refused);
                }
                (min, max)
            }
        };
        let written = match (min, max) {
            (0, MAXREPEAT) => "*".to_string(),
            (1, MAXREPEAT) => "+".to_string(),
            (0, 1) => "?".to_string(),
            (min, MAXREPEAT) => format!("{{{min},}}"),
            (min, max) if min == max => format!("{{{min}}}"),
            (min, max) => format!("{{{min},{max}}}"),
        };
        Ok(Some((min, max, written)))
    }

    /// An escape outside a class; the backslash is already read.
    fn escape(&mut self, mode: Mode) -> Read<(Kind, String, Width)> {
        let next = self.take().ok_or(Refused)?;
        let at = |text: &str| Ok((Kind::At, text.to_string(), Width::ZERO));
        let set = |text: String| Ok((Kind::Other, text, Width::ONE));
        match next {
            'A' => return at(r"\A"),
            'Z' => return at(r"\z"),
            // Word boundaries spelled out on `re`'s word characters, which
            // are not the engine's. Neither matches in an empty string.
            'b' => {
                let w = set_class('w', mode.ascii);
                return at(&format!("(?:(?<={w})(?!{w})|(?<!{w})(?={w}))"));
            }
            'B' => {
                let w = set_class('w', mode.ascii);
                return at(&format!(
                    "(?:(?!\\A\\z)(?:(?<={w})(?={w})|(?<!{w})(?!{w})))"
                ));
            }
            'd' | 'D' | 's' | 'S' | 'w' | 'W' => return set(set_class(next, mode.ascii)),
            _ => {}
        }
        if let Some(ch) = self.common_escape(next)? {
            return set(literal_in(mode, ch));
        }
        if next == '0' {
            let digits = self.take_while_in(2, |c| ('0'..='7').contains(&c));
            let code = u32::from_str_radix(&format!("0{digits}"), 8).unwrap_or(0);
            return set(literal_in(mode, char::from_u32(code).ok_or(Refused)?));
        }
        if next.is_ascii_digit() {
            let mut digits = next.to_string();
            if let Some(second) = self.peek().filter(char::is_ascii_digit) {
                self.pos += 1;
                digits.push(second);
                let third = self.peek().filter(|c| ('0'..='7').contains(c));
                if ('0'..='7').contains(&next) && ('0'..='7').contains(&second) && third.is_some() {
                    self.pos += 1;
                    digits.push(third.unwrap_or('0'));
                    let code = u32::from_str_radix(&digits, 8).unwrap_or(u32::MAX);
                    if code > 0o377 {
                        return Err(Refused);
                    }
                    return set(literal_in(mode, char::from_u32(code).ok_or(Refused)?));
                }
            }
            let group: usize = digits.parse().map_err(|_| Refused)?;
            if group >= self.group_widths.len() {
                return Err(Refused);
            }
            if !self.group_closed(group) {
                return Err(Refused);
            }
            self.check_lookbehind_group(group)?;
            let width = self.group_widths[group].unwrap_or(Width::ZERO);
            return Ok((Kind::Other, format!("(?:\\{group})"), width));
        }
        if next.is_ascii_alphabetic() {
            return Err(Refused);
        }
        set(literal_in(mode, next))
    }

    /// The escapes a class and the rest of a pattern share: control
    /// characters, `\x`, `\u`, `\U` and `\N{name}`. `None` when `next` is none
    /// of them.
    fn common_escape(&mut self, next: char) -> Read<Option<char>> {
        let control = match next {
            'a' => Some('\x07'),
            'f' => Some('\x0c'),
            'n' => Some('\n'),
            'r' => Some('\r'),
            't' => Some('\t'),
            'v' => Some('\x0b'),
            '\\' => Some('\\'),
            _ => None,
        };
        if control.is_some() {
            return Ok(control);
        }
        let digits = match next {
            'x' => 2,
            'u' => 4,
            'U' => 8,
            'N' => {
                if !self.take_if('{') {
                    return Err(Refused);
                }
                let name = self.until('}')?;
                return python_char_named(&name).map(Some).ok_or(Refused);
            }
            _ => return Ok(None),
        };
        let hex = self.take_while_in(digits, |c| c.is_ascii_hexdigit());
        if hex.chars().count() != digits {
            return Err(Refused);
        }
        let code = u32::from_str_radix(&hex, 16).map_err(|_| Refused)?;
        char::from_u32(code).map(Some).ok_or(Refused)
    }

    /// A member escape inside a class; the backslash is already read.
    fn class_escape(&mut self) -> Read<Member> {
        let next = self.take().ok_or(Refused)?;
        if next == 'b' {
            return Ok(Member::Char('\x08'));
        }
        if matches!(next, 'd' | 'D' | 's' | 'S' | 'w' | 'W') {
            return Ok(Member::Set(next));
        }
        if let Some(ch) = self.common_escape(next)? {
            return Ok(Member::Char(ch));
        }
        if ('0'..='7').contains(&next) {
            let more = self.take_while_in(2, |c| ('0'..='7').contains(&c));
            let code = u32::from_str_radix(&format!("{next}{more}"), 8).unwrap_or(u32::MAX);
            if code > 0o377 {
                return Err(Refused);
            }
            return char::from_u32(code).map(Member::Char).ok_or(Refused);
        }
        if next.is_ascii_digit() || next.is_ascii_alphabetic() {
            return Err(Refused);
        }
        Ok(Member::Char(next))
    }

    /// A class; the `[` is already read.
    fn class(&mut self, mode: Mode) -> Read<String> {
        let mut out = String::from("[");
        if self.take_if('^') {
            out.push('^');
        }
        let mut members = 0usize;
        // Under `i`, a class holding one of the four `re` folds together holds
        // them all.
        let mut dotted_i = false;
        let mut dotted_i_range = false;
        let mut write = |out: &mut String, member: Member| match member {
            Member::Char(ch) => {
                dotted_i |= DOTTED_I.contains(&ch);
                out.push_str(&literal(ch));
            }
            Member::Set(name) => out.push_str(&set_member(name, mode.ascii)),
        };
        loop {
            let this = self.take().ok_or(Refused)?;
            if this == ']' && members > 0 {
                break;
            }
            let first = if this == '\\' {
                self.class_escape()?
            } else {
                Member::Char(this)
            };
            members += 1;
            if !self.take_if('-') {
                write(&mut out, first);
                continue;
            }
            let that = self.take().ok_or(Refused)?;
            if that == ']' {
                write(&mut out, first);
                write(&mut out, Member::Char('-'));
                break;
            }
            let second = if that == '\\' {
                self.class_escape()?
            } else {
                Member::Char(that)
            };
            let (Member::Char(lo), Member::Char(hi)) = (first, second) else {
                return Err(Refused);
            };
            if hi < lo {
                return Err(Refused);
            }
            dotted_i_range |= DOTTED_I.iter().any(|c| (lo..=hi).contains(c));
            out.push_str(&format!("{}-{}", literal(lo), literal(hi)));
        }
        if mode.ignore_case && (dotted_i || dotted_i_range) {
            for ch in DOTTED_I {
                out.push_str(&literal(ch));
            }
        }
        out.push(']');
        Ok(out)
    }

    /// A group of any kind; the `(` is already read. `None` for a comment.
    fn group(&mut self, mode: Mode) -> Read<Option<(String, Width)>> {
        let mut capture = true;
        let mut name: Option<String> = None;
        let mut opening = String::from("(");
        let mut inner = mode;
        if self.take_if('?') {
            let char = self.take().ok_or(Refused)?;
            match char {
                'P' => {
                    if self.take_if('<') {
                        let wanted = self.until('>')?;
                        check_group_name(&wanted)?;
                        name = Some(wanted);
                    } else if self.take_if('=') {
                        let wanted = self.until(')')?;
                        check_group_name(&wanted)?;
                        let group = *self.names.get(&wanted).ok_or(Refused)?;
                        if !self.group_closed(group) {
                            return Err(Refused);
                        }
                        self.check_lookbehind_group(group)?;
                        let width = self.group_widths[group].unwrap_or(Width::ZERO);
                        return Ok(Some((format!("(?:\\{group})"), width)));
                    } else {
                        return Err(Refused);
                    }
                }
                ':' => {
                    capture = false;
                    opening = "(?:".to_string();
                }
                '#' => loop {
                    let (ch, escaped) = self.take_token()?.ok_or(Refused)?;
                    if ch == ')' && escaped.is_none() {
                        return Ok(None);
                    }
                },
                '=' | '!' | '<' => return self.lookaround(char, mode).map(Some),
                '(' => return self.conditional(mode).map(Some),
                '>' => {
                    capture = false;
                    opening = "(?>".to_string();
                }
                flag if FLAGS.contains(flag) || flag == '-' => {
                    let (on, off) = self.flags(flag)?;
                    capture = false;
                    // A type flag replaces the one in force: `a` turns ASCII
                    // classes on, `u` back off.
                    if on.contains('a') {
                        inner.ascii = true;
                    } else if on.contains('u') {
                        inner.ascii = false;
                    }
                    inner.ignore_case =
                        (mode.ignore_case || on.contains('i')) && !off.contains('i');
                    inner.verbose = (mode.verbose || on.contains('x')) && !off.contains('x');
                    inner.multiline = (mode.multiline || on.contains('m')) && !off.contains('m');
                    // `x` is applied by this reader and `u` is what a text
                    // pattern already is; the engine takes the rest.
                    let kept = |flags: &str| -> String {
                        flags.chars().filter(|c| "ims".contains(*c)).collect()
                    };
                    let (on, off) = (kept(&on), kept(&off));
                    opening = match (on.is_empty(), off.is_empty()) {
                        (true, true) => "(?:".to_string(),
                        (_, true) => format!("(?{on}:"),
                        _ => format!("(?{on}-{off}:"),
                    };
                }
                _ => return Err(Refused),
            }
        }
        let group = if capture {
            let group = self.group_widths.len();
            self.group_widths.push(None);
            if group >= MAXGROUPS {
                return Err(Refused);
            }
            if let Some(name) = name
                && self.names.insert(name, group).is_some()
            {
                return Err(Refused);
            }
            Some(group)
        } else {
            None
        };
        let (body, width) = self.sub(inner)?;
        if !self.take_if(')') {
            return Err(Refused);
        }
        if inner.ascii && inner.ignore_case && !body.is_empty() {
            // `re` folds case within ASCII alone there; the engine here folds
            // `k` into the Kelvin sign and `s` into the long s.
            self.unsupported = true;
        }
        if let Some(group) = group {
            self.group_widths[group] = Some(width);
        }
        Ok(Some((format!("{opening}{body})"), width)))
    }

    /// Inline flags after `(?`, starting with `first`: what is turned on and
    /// what off. Only a scoped group `(?flags-flags:…)` is read; flags that
    /// apply to the whole pattern are refused, since the pattern never starts
    /// where they are allowed.
    fn flags(&mut self, first: char) -> Read<(String, String)> {
        let mut on = String::new();
        let mut char = first;
        if char != '-' {
            loop {
                if char == 'L' || char == 't' {
                    return Err(Refused);
                }
                on.push(char);
                let types = on
                    .chars()
                    .filter(|c| "auL".contains(*c))
                    .collect::<String>();
                if types.chars().count() > 1
                    && types
                        .chars()
                        .any(|c| c != types.chars().next().unwrap_or(c))
                {
                    return Err(Refused);
                }
                char = self.take().ok_or(Refused)?;
                if ")-:".contains(char) {
                    break;
                }
                if !FLAGS.contains(char) {
                    return Err(Refused);
                }
            }
        }
        if char == ')' {
            return Err(Refused);
        }
        let mut off = String::new();
        if char == '-' {
            char = self.take().ok_or(Refused)?;
            if !FLAGS.contains(char) {
                return Err(Refused);
            }
            loop {
                if "auL".contains(char) {
                    return Err(Refused);
                }
                off.push(char);
                char = self.take().ok_or(Refused)?;
                if char == ':' {
                    break;
                }
                if !FLAGS.contains(char) {
                    return Err(Refused);
                }
            }
        }
        if off.contains('t') || on.chars().any(|c| off.contains(c)) {
            return Err(Refused);
        }
        Ok((on, off))
    }

    /// A look-ahead or look-behind; `(?` and `char` are already read.
    fn lookaround(&mut self, char: char, mode: Mode) -> Read<(String, Width)> {
        let (behind, kind) = if char == '<' {
            let kind = self.take().ok_or(Refused)?;
            if kind != '=' && kind != '!' {
                return Err(Refused);
            }
            (true, kind)
        } else {
            (false, char)
        };
        let outer = self.lookbehind_groups;
        if behind && outer.is_none() {
            self.lookbehind_groups = Some(self.group_widths.len());
        }
        let (body, width) = self.sub(mode)?;
        if behind && outer.is_none() {
            self.lookbehind_groups = None;
        }
        if !self.take_if(')') {
            return Err(Refused);
        }
        if behind && (width.lo > MAXCODE || width.lo != width.hi) {
            return Err(Refused);
        }
        let opening = if behind { "(?<" } else { "(?" };
        Ok((format!("{opening}{kind}{body})"), Width::ZERO))
    }

    /// A conditional `(?(group)yes|no)`; `(?(` is already read.
    fn conditional(&mut self, mode: Mode) -> Read<(String, Width)> {
        let name = self.until(')')?;
        let group = if name.chars().all(|c| c.is_ascii_digit()) {
            let group: usize = name.parse().unwrap_or(usize::MAX);
            if group == 0 || group >= MAXGROUPS {
                return Err(Refused);
            }
            self.conditional_refs.push(group);
            group
        } else {
            check_group_name(&name)?;
            *self.names.get(&name).ok_or(Refused)?
        };
        self.check_lookbehind_group(group)?;
        let (yes, yes_width) = self.sequence(mode)?;
        let (no, width) = if self.take_if('|') {
            let (no, no_width) = self.sequence(mode)?;
            if self.peek() == Some('|') {
                return Err(Refused);
            }
            let width = Width {
                lo: yes_width.lo.min(no_width.lo),
                hi: yes_width.hi.max(no_width.hi),
            };
            (Some(no), width)
        } else {
            (
                None,
                Width {
                    lo: 0,
                    hi: yes_width.hi,
                },
            )
        };
        if !self.take_if(')') {
            return Err(Refused);
        }
        let text = match no {
            Some(no) => format!("(?({group}){yes}|{no})"),
            None => format!("(?({group}){yes})"),
        };
        Ok((text, width))
    }
}

/// A group name `re` accepts: a Python identifier.
fn check_group_name(name: &str) -> Read<()> {
    let mut chars = name.chars();
    let first = chars.next().ok_or(Refused)?;
    if !(first == '_' || unicode_ident::is_xid_start(first)) {
        return Err(Refused);
    }
    if !chars.all(unicode_ident::is_xid_continue) {
        return Err(Refused);
    }
    Ok(())
}

/// The character `\N{name}` names in `re`.
///
/// `re` matches a name or a name alias regardless of case, but otherwise
/// exactly, and the names it builds rather than lists — Hangul syllables and
/// CJK unified ideographs — only in their own upper-case spelling. The
/// Unicode tables here match loosely, so a spelling they accept that differs
/// from the name only in spacing, hyphens or underscores is refused.
fn python_char_named(name: &str) -> Option<char> {
    if name.contains('_') || name.contains("  ") || name.starts_with(' ') || name.ends_with(' ') {
        return None;
    }
    let found = unicode_names2::character(name)?;
    let canonical = unicode_names2::name(found)?.to_string();
    if canonical.starts_with("HANGUL SYLLABLE ") || canonical.starts_with("CJK UNIFIED IDEOGRAPH-")
    {
        return (name == canonical).then_some(found);
    }
    let upper = name.to_ascii_uppercase();
    if upper == canonical {
        return Some(found);
    }
    let squash =
        |text: &str| -> String { text.chars().filter(|c| *c != ' ' && *c != '-').collect() };
    if squash(&upper) == squash(&canonical) {
        // The name itself, loosely spelled.
        return None;
    }
    // A name alias.
    Some(found)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pattern(text: &str) -> String {
        match translate(text) {
            Translated::Pattern(out) => out,
            other => panic!("{text}: {other:?}"),
        }
    }

    #[test]
    fn what_re_refuses_is_refused() {
        for refused in [
            "(",
            "a)",
            "[a",
            "[]",
            "\\",
            "\\x5",
            "\\x{52}",
            "\\u{52}",
            "\\U00110000",
            "\\q",
            "\\8",
            "(a)\\2",
            "\\1(a)",
            "(a\\1)",
            "[\\8]",
            "[\\777]",
            "\\777",
            "[\\d-z]",
            "[a-\\d]",
            "[z-a]",
            "[\\A]",
            "*a",
            "a**",
            "a{2}{3}",
            "^*",
            "\\b+",
            "x{3,2}",
            "a{4294967295}",
            "(?<n>a)",
            "(?P<1>a)",
            "(?P<a>x)(?P<a>y)",
            "(?P=a)",
            "(?P<a>x(?P=a))",
            "(?Px)",
            "(?i)",
            "(?aiR)",
            "(?L:a)",
            "(?au:a)",
            "(?-a:a)",
            "(?i-i:a)",
            "(?t:a)",
            "(?#a",
            "(?<=a+)b",
            "(?<=a|bc)d",
            "(?<=(a)\\1)b",
            "(?(2)a|b)(c)",
            "(?(1)a|b|c)(d)",
            "(?(0)a)",
            "(?(x)a)",
            "(?&a)",
            "\\N{NO SUCH NAME}",
            "\\N{LATIN_SMALL_LETTER_A}",
            "\\Nx",
            "\\N{}",
            "\\N{cjk unified ideograph-4e00}",
            "(?x:a#)",
        ] {
            assert_eq!(translate(refused), Translated::Refused, "{refused}");
        }
    }

    #[test]
    fn what_re_reads_is_written_for_the_engine() {
        let wrapped = |inner: &str| format!(r"^(?:{inner})(?=\n?\z)");
        assert_eq!(pattern("Read$|Write"), wrapped(r"Read(?=\n?\z)|Write"));
        assert_eq!(pattern("(?m:a$)"), wrapped("(?m:a$)"));
        assert_eq!(pattern("\\Z"), wrapped(r"\z"));
        assert_eq!(pattern("a{,2}+"), wrapped("(?>(?:a){0,2})"));
        assert_eq!(pattern("a{"), wrapped("a\\x{7b}"));
        assert_eq!(pattern("[]a-c]"), wrapped("[\\x{5d}a-c]"));
        assert_eq!(pattern("[\\w-]"), wrapped("[\\p{L}\\p{N}\\x{5f}\\x{2d}]"));
        assert_eq!(pattern("[^\\S]"), wrapped("[^[^\\s\\x{1c}-\\x{1f}]]"));
        assert_eq!(pattern("(?i:i)"), wrapped("(?i:[Ii\\x{130}\\x{131}])"));
        assert_eq!(pattern("(?x: a b # c\n)"), wrapped("(?:ab)"));
        assert_eq!(pattern("(?u:a)"), wrapped("(?:a)"));
        assert_eq!(pattern("\\0\\012"), wrapped("\\x{0}\\x{a}"));
        assert_eq!(pattern("\\N{em dash}"), wrapped("\\x{2014}"));
        assert_eq!(pattern("\\N{BYTE ORDER MARK}"), wrapped("\\x{feff}"));
        assert_eq!(pattern("(?P<n>a)(?P=n)"), wrapped("(a)(?:\\1)"));
        assert_eq!(pattern("(?<=a|b)c"), wrapped("(?<=a|b)c"));
        assert_eq!(pattern("(a)(?(1)b|c)"), wrapped("(a)(?(1)b|c)"));
        // A pattern may close the wrapper's group itself, as it may in `re`.
        assert_eq!(pattern("a)|(b"), r"^(?:a)|(b)(?=\n?\z)");
        assert_eq!(pattern("(?a:\\d)"), wrapped("(?:[\\x{30}-\\x{39}])"));
    }

    #[test]
    fn what_re_reads_and_the_engine_cannot_is_unsupported() {
        assert_eq!(translate("(?ai:k)"), Translated::Unsupported);
        assert_eq!(translate("(?a:(?i:k))"), Translated::Unsupported);
    }
}
