// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! `template.format_map(_Missing(fields))` (`session_compaction.py:129-133`,
//! `SummaryPrompts.rules`, `_Run.text`): Python's `str.format_map` over a
//! mapping that leaves an unknown placeholder in place, so a host text with
//! its own braces formats.
//!
//! The part of the format mini-language a summary prompt plausibly uses is
//! rendered - `{{`, `}}`, `{name}`, `{name!s}`, `{name!r}`,
//! `{name:[[fill]align][width][,|_]}`; a field of another form
//! (`{name.attr}`, `{name[0]}`, a nested `{}` in the spec, another conversion)
//! is refused with an error rather than rendered differently.

use crate::prompts::str_repr;

/// A value of the mapping.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum FormatValue<'a> {
    /// A string.
    Str(&'a str),
    /// An integer.
    Int(i64),
}

/// The exception `str.format_map` raises.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FormatError {
    /// The Python class name: `ValueError`, `AttributeError`, `KeyError`.
    pub class: &'static str,
    /// The exception's message.
    pub message: String,
}

impl FormatError {
    fn value(message: impl Into<String>) -> Self {
        Self {
            class: "ValueError",
            message: message.into(),
        }
    }
}

impl std::fmt::Display for FormatError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.class, self.message)
    }
}

/// `template.format_map(_Missing(fields))`.
pub fn format_missing(
    template: &str,
    fields: &[(&str, FormatValue<'_>)],
) -> Result<String, FormatError> {
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '}' => {
                return Err(FormatError::value(
                    "Single '}' encountered in format string",
                ));
            }
            '{' => {
                if chars.peek().is_none() {
                    return Err(FormatError::value(
                        "Single '{' encountered in format string",
                    ));
                }
                let mut field = String::new();
                let mut depth = 1;
                loop {
                    let Some(next) = chars.next() else {
                        return Err(FormatError::value("expected '}' before end of string"));
                    };
                    match next {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    field.push(next);
                }
                out.push_str(&render_field(&field, fields)?);
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

fn unsupported(field: &str) -> FormatError {
    FormatError::value(format!(
        "format field {{{field}}} uses a form of str.format this runtime does not render"
    ))
}

fn render_field(field: &str, fields: &[(&str, FormatValue<'_>)]) -> Result<String, FormatError> {
    let (head, spec) = match field.find(':') {
        Some(at) => (&field[..at], &field[at + 1..]),
        None => (field, ""),
    };
    let (name_part, conversion) = match head.find('!') {
        Some(at) => (&head[..at], Some(&head[at + 1..])),
        None => (head, None),
    };
    let first_end = name_part.find(['.', '[']).unwrap_or(name_part.len());
    let first = &name_part[..first_end];
    if first.is_empty() || first.chars().all(|c| c.is_ascii_digit()) {
        return Err(FormatError::value(
            "Format string contains positional fields",
        ));
    }
    if first_end != name_part.len() || spec.contains('{') {
        return Err(unsupported(field));
    }
    match fields.iter().find(|(name, _)| *name == first) {
        Some((_, value)) => apply(*value, conversion, spec, field),
        None => {
            let literal = format!("{{{first}}}");
            apply(FormatValue::Str(&literal), conversion, spec, field)
        }
    }
}

fn apply(
    value: FormatValue<'_>,
    conversion: Option<&str>,
    spec: &str,
    field: &str,
) -> Result<String, FormatError> {
    let converted = match conversion {
        None | Some("s") => None,
        Some("r") => Some(match value {
            FormatValue::Str(text) => str_repr(text),
            FormatValue::Int(n) => n.to_string(),
        }),
        Some(_) => return Err(unsupported(field)),
    };
    let (text, numeric) = match (converted, value) {
        (Some(text), _) => (text, false),
        (None, FormatValue::Str(text)) => (text.to_string(), false),
        (None, FormatValue::Int(n)) => (n.to_string(), true),
    };
    if spec.is_empty() {
        return Ok(text);
    }
    apply_spec(&text, numeric, spec).ok_or_else(|| unsupported(field))
}

/// `[[fill]align][width][,|_]`.
fn apply_spec(text: &str, numeric: bool, spec: &str) -> Option<String> {
    let chars: Vec<char> = spec.chars().collect();
    let mut i = 0;
    let is_align = |c: char| matches!(c, '<' | '>' | '^');
    let (fill, align) = if chars.len() >= 2 && is_align(chars[1]) {
        i = 2;
        (chars[0], Some(chars[1]))
    } else if !chars.is_empty() && is_align(chars[0]) {
        i = 1;
        (' ', Some(chars[0]))
    } else {
        (' ', None)
    };
    let digits: String = chars[i..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    i += digits.chars().count();
    let width: usize = if digits.is_empty() {
        0
    } else {
        digits.parse().ok()?
    };
    let grouping = chars.get(i).copied().filter(|c| *c == ',' || *c == '_');
    if grouping.is_some() {
        i += 1;
    }
    if i != chars.len() || (grouping.is_some() && !numeric) {
        return None;
    }
    let body = match grouping {
        Some(sep) => group_digits(text, sep),
        None => text.to_string(),
    };
    let len = body.chars().count();
    if len >= width {
        return Some(body);
    }
    let pad = width - len;
    let align = align.unwrap_or(if numeric { '>' } else { '<' });
    let fill_n = |n: usize| std::iter::repeat_n(fill, n).collect::<String>();
    Some(match align {
        '<' => format!("{body}{}", fill_n(pad)),
        '>' => format!("{}{body}", fill_n(pad)),
        _ => format!("{}{body}{}", fill_n(pad / 2), fill_n(pad - pad / 2)),
    })
}

fn group_digits(text: &str, sep: char) -> String {
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text),
    };
    let mut out = String::new();
    for (index, c) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    format!("{sign}{out}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_unknown_placeholder_stays_as_written() {
        let fields = [("language", FormatValue::Str("French"))];
        assert_eq!(
            format_missing("in {language}, {nope}, {{x}}", &fields).unwrap(),
            "in French, {nope}, {x}"
        );
    }

    #[test]
    fn numbers_and_specs_render_as_python_does() {
        let fields = [
            ("n", FormatValue::Int(1234567)),
            ("s", FormatValue::Str("ab")),
        ];
        assert_eq!(
            format_missing("{n:,}|{s:>5}|{s!r}|{n:*^11}", &fields).unwrap(),
            "1,234,567|   ab|'ab'|**1234567**"
        );
    }

    #[test]
    fn broken_braces_are_a_value_error() {
        assert_eq!(
            format_missing("a } b", &[]).unwrap_err().class,
            "ValueError"
        );
        assert_eq!(format_missing("a {", &[]).unwrap_err().class, "ValueError");
        assert_eq!(
            format_missing("{0}", &[]).unwrap_err().message,
            "Format string contains positional fields"
        );
        assert_eq!(
            format_missing("{x", &[]).unwrap_err().message,
            "expected '}' before end of string"
        );
    }
}
