// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Jinja2's `striptags` (MarkupSafe's `Markup.striptags` and Python's
//! `html.unescape`) and `wordwrap` (Python's `textwrap.wrap`), as the
//! reference runs them.

use minijinja::value::{Rest, ValueOrKwargs};
use minijinja::{Error, Value};

use super::env::{py_isspace, py_splitlines};
use super::html_entities::{HTML5, INVALID_CHARREFS, INVALID_CODEPOINTS};
use super::value::{py_str, type_error};

/// `textwrap`'s default `width` in Jinja2's `wordwrap`.
const WORDWRAP_WIDTH: i64 = 79;
/// The longest name `html.unescape` reads after `&`.
const CHARREF_NAME_MAX: usize = 32;
/// Unicode's replacement character, for a numeric reference outside it.
const REPLACEMENT: char = '\u{FFFD}';
/// The first and last surrogate and the last code point.
const SURROGATES: std::ops::RangeInclusive<u32> = 0xD800..=0xDFFF;
const MAX_CODE_POINT: u32 = 0x10FFFF;

/// `Markup(str(value)).striptags()`.
pub(crate) fn filter_striptags(value: Value) -> Result<Value, Error> {
    let mut text = py_str(&value)?;
    while let Some(start) = text.find("<!--") {
        let Some(end) = text[start..].find("-->").map(|e| e + start) else {
            break;
        };
        text = format!("{}{}", &text[..start], &text[end + 3..]);
    }
    while let Some(start) = text.find('<') {
        let Some(end) = text[start..].find('>').map(|e| e + start) else {
            break;
        };
        text = format!("{}{}", &text[..start], &text[end + 1..]);
    }
    let collapsed: Vec<&str> = text.split(py_isspace).filter(|w| !w.is_empty()).collect();
    Ok(Value::from(unescape(&collapsed.join(" "))))
}

/// Python's `html.unescape`.
pub(crate) fn unescape(text: &str) -> String {
    if !text.contains('&') {
        return text.to_string();
    }
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len());
    let mut i = 0;
    while i < chars.len() {
        if chars[i] != '&' {
            out.push(chars[i]);
            i += 1;
            continue;
        }
        match charref(&chars, i + 1) {
            Some((end, replaced)) => {
                out.push_str(&replaced);
                i = end;
            }
            None => {
                out.push('&');
                i += 1;
            }
        }
    }
    out
}

/// The reference after `&` at `start` (`_charref` of `html`): where it ends
/// and what replaces it.
fn charref(chars: &[char], start: usize) -> Option<(usize, String)> {
    let first = *chars.get(start)?;
    if first == '#' {
        let hex = matches!(chars.get(start + 1), Some('x' | 'X'));
        let digits_at = if hex { start + 2 } else { start + 1 };
        let mut end = digits_at;
        while end < chars.len()
            && (if hex {
                chars[end].is_ascii_hexdigit()
            } else {
                chars[end].is_ascii_digit()
            })
        {
            end += 1;
        }
        if end == digits_at {
            // `&#` without digits is a named reference attempt: `#` is not
            // a name character, so nothing matches.
            return None;
        }
        let digits: String = chars[digits_at..end].iter().collect();
        if chars.get(end) == Some(&';') {
            end += 1;
        }
        let num = u32::from_str_radix(&digits, if hex { 16 } else { 10 }).unwrap_or(u32::MAX);
        if let Ok(at) = INVALID_CHARREFS.binary_search_by_key(&num, |(n, _)| *n) {
            return Some((end, INVALID_CHARREFS[at].1.to_string()));
        }
        if SURROGATES.contains(&num) || num > MAX_CODE_POINT {
            return Some((end, REPLACEMENT.to_string()));
        }
        if INVALID_CODEPOINTS.binary_search(&num).is_ok() {
            return Some((end, String::new()));
        }
        return Some((end, char::from_u32(num).unwrap_or(REPLACEMENT).to_string()));
    }
    // `[^\t\n\f <&#;]{1,32};?`
    let mut end = start;
    while end < chars.len()
        && end - start < CHARREF_NAME_MAX
        && !matches!(
            chars[end],
            '\t' | '\n' | '\x0c' | ' ' | '<' | '&' | '#' | ';'
        )
    {
        end += 1;
    }
    if end == start {
        return None;
    }
    if chars.get(end) == Some(&';') {
        end += 1;
    }
    let name: String = chars[start..end].iter().collect();
    if let Some(found) = html5(&name) {
        return Some((end, found.to_string()));
    }
    let name_chars: Vec<char> = name.chars().collect();
    for cut in (2..name_chars.len()).rev() {
        let prefix: String = name_chars[..cut].iter().collect();
        if let Some(found) = html5(&prefix) {
            let rest: String = name_chars[cut..].iter().collect();
            return Some((end, format!("{found}{rest}")));
        }
    }
    Some((end, format!("&{name}")))
}

fn html5(name: &str) -> Option<&'static str> {
    HTML5
        .binary_search_by(|(n, _)| (*n).cmp(name))
        .ok()
        .map(|at| HTML5[at].1)
}

/// `wordwrap(s, width=79, break_long_words=True, wrapstring=None,
/// break_on_hyphens=True)`.
pub(crate) fn filter_wordwrap(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = super::env::bind(
        "do_wordwrap",
        &args,
        &[
            "width",
            "break_long_words",
            "wrapstring",
            "break_on_hyphens",
        ],
    )?;
    let Some(text) = value.as_str() else {
        return Err(type_error(format!(
            "wordwrap needs a string, not {}",
            super::value::py_type_name(&value)
        )));
    };
    let width = match &bound[0] {
        Some(width) => super::env::int_of(width)?,
        None => WORDWRAP_WIDTH,
    };
    let break_long = bound[1].as_ref().is_none_or(Value::is_true);
    let wrapstring = match &bound[2] {
        Some(w) if !w.is_none() => py_str(w)?,
        _ => "\n".to_string(),
    };
    let hyphens = bound[3].as_ref().is_none_or(Value::is_true);
    let minor = crate::runtime::text_analysis::python_minor();
    let mut paragraphs = Vec::new();
    for line in py_splitlines(text) {
        let wrapped = wrap(&line, width, break_long, hyphens, minor)?;
        paragraphs.push(wrapped.join(&wrapstring));
    }
    Ok(Value::from(paragraphs.join(&wrapstring)))
}

/// `textwrap`'s whitespace (`_whitespace`).
fn is_ws(c: char) -> bool {
    matches!(c, '\t' | '\n' | '\x0b' | '\x0c' | '\r' | ' ')
}

/// `\w` of Python's `re`.
fn is_word(c: char) -> bool {
    crate::runtime::text_analysis::pystr::is_word(c)
}

/// `[^\d\W]`: a word character that is not a digit.
fn is_letter(c: char) -> bool {
    is_word(c) && !crate::runtime::text_analysis::pystr::is_digit(c)
}

/// `[\w!"'&.,?]`.
fn is_word_punct(c: char) -> bool {
    is_word(c) || matches!(c, '!' | '"' | '\'' | '&' | '.' | ',' | '?')
}

fn at(chars: &[char], i: isize) -> Option<char> {
    usize::try_from(i).ok().and_then(|i| chars.get(i).copied())
}

/// A run of at least two `-` at `i` followed by a word character.
fn dashes_then_word(chars: &[char], i: usize) -> bool {
    let mut end = i;
    while chars.get(end) == Some(&'-') {
        end += 1;
    }
    end - i >= 2 && chars.get(end).is_some_and(|c| is_word(*c))
}

/// Where the match of `TextWrapper.wordsep_re` that starts at `i` ends.
fn wordsep_end(chars: &[char], i: usize) -> usize {
    // Any whitespace.
    if is_ws(chars[i]) {
        let mut end = i;
        while end < chars.len() && is_ws(chars[end]) {
            end += 1;
        }
        return end;
    }
    // An em-dash between words.
    if i > 0 && is_word_punct(chars[i - 1]) && dashes_then_word(chars, i) {
        let mut end = i;
        while chars.get(end) == Some(&'-') {
            end += 1;
        }
        return end;
    }
    // A word, possibly hyphenated: the shortest run of non-whitespace
    // after which one of the three endings matches.
    let mut j = i + 1;
    loop {
        let ji = j as isize;
        let hyphenated = chars.get(j) == Some(&'-')
            && ((at(chars, ji - 2).is_some_and(is_letter)
                && at(chars, ji - 1).is_some_and(is_letter))
                || (at(chars, ji - 3).is_some_and(is_letter)
                    && at(chars, ji - 2) == Some('-')
                    && at(chars, ji - 1).is_some_and(is_letter)))
            && at(chars, ji + 1).is_some_and(is_letter)
            && (at(chars, ji + 2).is_some_and(is_letter)
                || (at(chars, ji + 2) == Some('-') && at(chars, ji + 3).is_some_and(is_letter)));
        if hyphenated {
            return j + 1;
        }
        if j == chars.len() || is_ws(chars[j]) {
            return j;
        }
        if is_word_punct(chars[j - 1]) && dashes_then_word(chars, j) {
            return j;
        }
        j += 1;
    }
}

/// `TextWrapper._split`: the chunks of `text`.
fn chunks(text: &str, hyphens: bool) -> Vec<Vec<char>> {
    let chars: Vec<char> = text.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let end = if hyphens {
            wordsep_end(&chars, i)
        } else if is_ws(chars[i]) {
            (i..chars.len())
                .find(|&e| !is_ws(chars[e]))
                .unwrap_or(chars.len())
        } else {
            (i..chars.len())
                .find(|&e| is_ws(chars[e]))
                .unwrap_or(chars.len())
        };
        out.push(chars[i..end].to_vec());
        i = end;
    }
    out
}

/// `chunk.strip() == ''` of Python.
fn blank(chunk: &[char]) -> bool {
    chunk.iter().all(|c| py_isspace(*c))
}

/// `textwrap.wrap(text, width, expand_tabs=False, replace_whitespace=False,
/// break_long_words, break_on_hyphens)` of CPython `3.<minor>`.
fn wrap(
    text: &str,
    width: i64,
    break_long: bool,
    hyphens: bool,
    minor: u32,
) -> Result<Vec<String>, Error> {
    if width <= 0 {
        return Err(Error::new(
            minijinja::ErrorKind::InvalidOperation,
            format!("\u{1}ValueError:invalid width {width} (must be > 0)"),
        ));
    }
    let width = usize::try_from(width).unwrap_or(usize::MAX);
    let mut stack = chunks(text, hyphens);
    stack.reverse();
    let mut lines: Vec<String> = Vec::new();
    while !stack.is_empty() {
        let mut line: Vec<Vec<char>> = Vec::new();
        let mut len = 0usize;
        if !lines.is_empty() && stack.last().is_some_and(|c| blank(c)) {
            stack.pop();
        }
        while let Some(chunk) = stack.last() {
            if len + chunk.len() <= width {
                len += chunk.len();
                line.push(stack.pop().unwrap_or_default());
            } else {
                break;
            }
        }
        if stack.last().is_some_and(|c| c.len() > width) {
            long_word(
                &mut stack, &mut line, len, width, break_long, hyphens, minor,
            );
        }
        if line.last().is_some_and(|c| blank(c)) {
            line.pop();
        }
        if !line.is_empty() {
            lines.push(line.iter().flatten().collect());
        }
    }
    Ok(lines)
}

/// `TextWrapper._handle_long_word` of CPython `3.<minor>`.
fn long_word(
    stack: &mut Vec<Vec<char>>,
    line: &mut Vec<Vec<char>>,
    len: usize,
    width: usize,
    break_long: bool,
    hyphens: bool,
    minor: u32,
) {
    let space_left = if width < 1 { 1 } else { width - len };
    // CPython 3.13 and later break a long word only into a line with room
    // left; 3.12 breaks an empty head off, which leaves the line's trailing
    // blank chunk in place.
    if break_long && (space_left > 0 || minor < 13) {
        let Some(chunk) = stack.last_mut() else {
            return;
        };
        let mut end = space_left;
        if hyphens && chunk.len() > space_left {
            let hyphen = chunk[..space_left.min(chunk.len())]
                .iter()
                .rposition(|c| *c == '-');
            if let Some(hyphen) = hyphen
                && hyphen > 0
                && chunk[..hyphen].iter().any(|c| *c != '-')
            {
                end = hyphen + 1;
            }
        }
        let end = end.min(chunk.len());
        let head = chunk[..end].to_vec();
        let tail = chunk[end..].to_vec();
        line.push(head);
        *chunk = tail;
    } else if line.is_empty()
        && let Some(chunk) = stack.pop()
    {
        line.push(chunk);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrapped(text: &str, width: i64, minor: u32) -> Vec<String> {
        wrap(text, width, true, true, minor).expect("a positive width")
    }

    /// `textwrap.wrap('one two three', 4)`: from CPython 3.13 a long word is
    /// broken only into a line with room left, so a full line keeps no
    /// trailing blank.
    #[test]
    fn a_full_line_keeps_its_trailing_blank_on_3_12_only() {
        assert_eq!(
            wrapped("one two three", 2, 12),
            ["on", "e ", "tw", "o ", "th", "re", "e"]
        );
        for minor in [13, 14, 15] {
            assert_eq!(
                wrapped("one two three", 2, minor),
                ["on", "e", "tw", "o", "th", "re", "e"]
            );
        }
        // Where the line has room, the interpreters agree.
        for minor in [12, 13, 14, 15] {
            assert_eq!(wrapped("aaa bbb ccc ddd", 7, minor), ["aaa bbb", "ccc ddd"]);
        }
    }
}
