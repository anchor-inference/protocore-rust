// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! The MiniJinja environment configured as the reference's
//! `SandboxedEnvironment(undefined=StrictUndefined, autoescape=False,
//! keep_trailing_newline=False, trim_blocks=True, lstrip_blocks=True)`.
//!
//! The engine's defaults differ from Jinja2 where a Python object's own
//! behaviour shows through: `str()` of a float, `str.join`, the Python methods
//! a template calls on a dict or a string, the filters, tests and globals one
//! has and the other has not. Each of those is set here to what the
//! reference does; what stays different is listed in `docs/native/prompts.md`.

use std::fmt::Write as _;

use minijinja::syntax::SyntaxConfig;
use minijinja::value::{Rest, Tuple, ValueKind, ValueOrKwargs};
use minijinja::{AutoEscape, Environment, Error, ErrorKind, State, UndefinedBehavior, Value};

use super::value::{Invalid, OrderedMap, dict_method, float_repr, py_repr, py_str, type_error};
use crate::runtime::text_analysis::{pystr, python_minor};

/// Detail prefix of an error that carries the message Jinja2's undefined
/// gives (an unknown method of a value: `'None' has no attribute 'get'`).
pub(crate) const MISSING_TAG: &str = "\u{1}Missing:";

/// Detail of the error for a method called on an undefined value; the
/// provider names the value from the template source.
pub(crate) const UNDEFINED_RECEIVER: &str = super::value::UNDEFINED_OPERAND;

/// Detail prefix of an error that carries a sandbox violation.
pub(crate) const SECURITY_TAG: &str = "\u{1}SecurityError:";

/// Detail prefix of an `OverflowError` of the reference.
pub(crate) const OVERFLOW_TAG: &str = "\u{1}OverflowError:";

/// The sandbox's `MAX_RANGE`: the longest `range()` a template may build.
const SANDBOX_MAX_RANGE: i64 = 100_000;

/// Jinja2's `truncate.leeway` policy default.
const TRUNCATE_LEEWAY: usize = 5;
/// Jinja2's `truncate` default length.
const TRUNCATE_LENGTH: i64 = 255;
/// Jinja2's `center` default width.
const CENTER_WIDTH: i64 = 80;
/// Jinja2's `indent` default width.
const INDENT_WIDTH: i64 = 4;

/// Filters MiniJinja has and Jinja2 has not: a template using one fails in
/// the reference.
const ENGINE_ONLY_FILTERS: &[&str] = &["split", "lines", "bool", "chain", "zip"];
/// Tests MiniJinja has and Jinja2 has not.
const ENGINE_ONLY_TESTS: &[&str] = &["safe", "int"];
/// Globals MiniJinja has and Jinja2 has not (`debug` dumps the context).
const ENGINE_ONLY_GLOBALS: &[&str] = &["debug"];

/// A fresh environment with the reference's configuration; the caller adds
/// the loader.
pub(crate) fn environment() -> Environment<'static> {
    let mut env = Environment::new();
    env.set_undefined_behavior(UndefinedBehavior::Strict);
    env.set_debug(true);
    env.set_auto_escape_callback(|_| AutoEscape::None);
    // The loader normalises newlines and drops one trailing newline as
    // Jinja2's lexer does, so the engine keeps whatever it is handed.
    let syntax = SyntaxConfig::builder()
        .trim_blocks(true)
        .lstrip_blocks(true)
        .keep_trailing_newline(true)
        .build();
    if let Ok(syntax) = syntax {
        env.set_syntax(syntax);
    }
    env.set_formatter(|out, _state, value| {
        let text = format_value(value)?;
        out.write_str(&text)
            .map_err(|_| Error::from(ErrorKind::WriteFailure))
    });
    env.set_unknown_method_callback(call_method);
    for name in ENGINE_ONLY_FILTERS {
        env.remove_filter(name);
    }
    for name in ENGINE_ONLY_TESTS {
        env.remove_test(name);
    }
    for name in ENGINE_ONLY_GLOBALS {
        env.remove_global(name);
    }
    env.add_filter("join", filter_join);
    env.add_filter("default", filter_default);
    env.add_filter("d", filter_default);
    env.add_filter("attr", filter_attr);
    env.add_filter("pprint", |v: Value| -> Result<Value, Error> {
        Ok(Value::from(super::value::py_pformat(&v)?))
    });
    env.add_filter("filesizeformat", filter_filesizeformat);
    env.add_filter("urlencode", filter_urlencode);
    env.add_filter("xmlattr", filter_xmlattr);
    env.add_filter("string", filter_string);
    env.add_filter("upper", |v: Value| -> Result<Value, Error> {
        Ok(Value::from(pystr::upper(&py_str(&v)?)))
    });
    env.add_filter("lower", |v: Value| -> Result<Value, Error> {
        Ok(Value::from(pystr::lower(&py_str(&v)?)))
    });
    env.add_filter("title", filter_title);
    env.add_filter("capitalize", |v: Value| -> Result<Value, Error> {
        Ok(Value::from(py_capitalize(&py_str(&v)?)))
    });
    env.add_filter("trim", filter_trim);
    env.add_filter("center", filter_center);
    env.add_filter("wordcount", filter_wordcount);
    env.add_filter("truncate", filter_truncate);
    env.add_filter("indent", filter_indent);
    env.add_filter("replace", filter_replace);
    env.add_filter("round", filter_round);
    env.add_filter("int", filter_int);
    env.add_filter("float", filter_float);
    env.add_filter("escape", filter_escape);
    env.add_filter("e", filter_escape);
    env.add_filter("forceescape", filter_escape);
    env.add_filter("tojson", filter_tojson);
    env.add_filter("format", filter_format);
    env.add_filter("striptags", super::text::filter_striptags);
    env.add_filter("wordwrap", super::text::filter_wordwrap);
    env.add_filter("map", super::filters::filter_map);
    env.add_filter("sort", super::filters::filter_sort);
    env.add_filter("unique", super::filters::filter_unique);
    env.add_filter("min", super::filters::filter_min);
    env.add_filter("max", super::filters::filter_max);
    env.add_filter("sum", super::filters::filter_sum);
    env.add_filter("groupby", super::filters::filter_groupby);
    env.add_filter("selectattr", super::filters::filter_selectattr);
    env.add_filter("rejectattr", super::filters::filter_rejectattr);
    env.add_test("callable", |v: Value| -> Result<bool, Error> {
        // A Python method named without a call (`s.upper`) is no value in
        // the engine: it arrives undefined, where Jinja2 has the method.
        // Neither answer is known to be the reference's, so it is refused.
        if v.is_undefined() {
            return Err(type_error(
                "'is callable' of an undefined value: the native template engine has no value for \
                 a method of a str, list or dict named without a call, so it cannot answer as Jinja2"
                    .to_string(),
            ));
        }
        Ok(v.as_object().is_some_and(|o| {
            o.repr() == minijinja::value::ObjectRepr::Plain && v.kind() == ValueKind::Plain
        }))
    });
    // An attribute the sandbox refused is an undefined in Jinja2.
    env.add_test("defined", |v: Value| !v.is_undefined() && !Invalid::is(&v));
    env.add_test("undefined", |v: Value| v.is_undefined() || Invalid::is(&v));
    env.add_function("range", py_range);
    for (name, kind) in UNPROVIDED_GLOBALS {
        env.add_global(*name, Value::from_object(Unprovided { name, kind }));
    }
    env
}

/// Jinja2's globals the engine does not provide, with the kind of object the
/// reference's is (`lipsum` is a function, `cycler` and `joiner` classes).
const UNPROVIDED_GLOBALS: &[(&str, &str)] = &[
    ("lipsum", "function"),
    ("cycler", "type"),
    ("joiner", "type"),
];

/// A global of Jinja2 the engine does not provide. It is defined (so
/// `is defined` answers as on the reference), its internals are refused as
/// the sandbox refuses them, and any use of it - a call, a method, printing
/// it - fails loudly rather than render something else.
#[derive(Debug)]
struct Unprovided {
    name: &'static str,
    kind: &'static str,
}

impl Unprovided {
    fn refused(&self) -> Error {
        type_error(format!(
            "{}() is a Jinja2 global the native template engine does not provide",
            self.name
        ))
    }
}

impl minijinja::value::Object for Unprovided {
    fn repr(self: &std::sync::Arc<Self>) -> minijinja::value::ObjectRepr {
        minijinja::value::ObjectRepr::Plain
    }

    fn get_value(self: &std::sync::Arc<Self>, key: &Value) -> Option<Value> {
        let name = key.as_str()?;
        (name.starts_with("__") || (self.kind == "type" && name == "mro")).then(|| {
            Value::from_object(Invalid {
                message: format!(
                    "access to attribute {} of {} object is unsafe.",
                    super::value::str_repr(name),
                    super::value::str_repr(self.kind)
                ),
            })
        })
    }

    fn call(
        self: &std::sync::Arc<Self>,
        _state: &mut State<'_, '_>,
        _args: &[Value],
    ) -> Result<Value, Error> {
        Err(self.refused())
    }

    fn call_method(
        self: &std::sync::Arc<Self>,
        _state: &mut State<'_, '_>,
        _method: &str,
        _args: &[Value],
    ) -> Result<Value, Error> {
        Err(self.refused())
    }

    /// Printing it is refused ([`format_value`]); this text is for the
    /// engine's own conversions, which cannot fail.
    fn render(self: &std::sync::Arc<Self>, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "<Jinja2 global {}, not provided natively>", self.name)
    }
}

/// What `{{ value }}` writes: Python's `str()`.
fn format_value(value: &Value) -> Result<String, Error> {
    if value.is_undefined() {
        // The engine stops a strict undefined before it is printed; what
        // reaches here is the value of an inline `if` without `else`, which
        // Jinja2 prints as nothing.
        return Ok(String::new());
    }
    if let Some(invalid) = value.downcast_object_ref::<Invalid>() {
        return Err(Error::new(
            ErrorKind::UndefinedError,
            format!("{SECURITY_TAG}{}", invalid.message),
        ));
    }
    if let Some(unprovided) = value.downcast_object_ref::<Unprovided>() {
        return Err(unprovided.refused());
    }
    py_str(value)
}

/// Positional and keyword arguments bound to `names` the way a Python
/// function binds them.
pub(crate) fn bind(
    func: &str,
    args: &[Value],
    names: &[&str],
) -> Result<Vec<Option<Value>>, Error> {
    let mut bound: Vec<Option<Value>> = vec![None; names.len()];
    let (positional, kwargs) = match args.last() {
        Some(last) if last.is_kwargs() => (&args[..args.len() - 1], Some(last)),
        _ => (args, None),
    };
    if positional.len() > names.len() {
        return Err(type_error(format!(
            "{func}() takes at most {} positional arguments ({} given)",
            names.len(),
            positional.len()
        )));
    }
    for (slot, value) in bound.iter_mut().zip(positional) {
        *slot = Some(value.clone());
    }
    if let Some(kwargs) = kwargs {
        for key in kwargs.try_iter()? {
            let name = key.as_str().unwrap_or_default().to_string();
            let Some(idx) = names.iter().position(|n| *n == name) else {
                return Err(type_error(format!(
                    "{func}() got an unexpected keyword argument '{name}'"
                )));
            };
            if bound[idx].is_some() {
                return Err(type_error(format!(
                    "{func}() got multiple values for argument '{name}'"
                )));
            }
            bound[idx] = Some(kwargs.get_item(&key)?);
        }
    }
    Ok(bound)
}

fn opt_bool(value: &Option<Value>) -> bool {
    value.as_ref().is_some_and(Value::is_true)
}

pub(crate) fn int_of(value: &Value) -> Result<i64, Error> {
    if value.kind() == ValueKind::Bool {
        return Ok(i64::from(value.is_true()));
    }
    value.as_i64().ok_or_else(|| {
        type_error(format!(
            "an integer is required, not {}",
            py_repr(value).unwrap_or_default()
        ))
    })
}

/// The items a Python `for` over `value` gives: characters of a string, keys
/// of a dict, items of a sequence.
fn py_iter(value: &Value) -> Result<Vec<Value>, Error> {
    if let Some(text) = value.as_str() {
        return Ok(text.chars().map(|c| Value::from(c.to_string())).collect());
    }
    if value.is_undefined() {
        return Err(Error::new(
            ErrorKind::UndefinedError,
            super::value::UNDEFINED_OPERAND,
        ));
    }
    Ok(value.try_iter()?.collect())
}

fn filter_join(_state: &State, value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("join", &args, &["d", "attribute"])?;
    let joiner = match &bound[0] {
        Some(d) => py_str(d)?,
        None => String::new(),
    };
    let mut items = py_iter(&value)?;
    if let Some(attribute) = &bound[1] {
        let mut found = Vec::with_capacity(items.len());
        for item in &items {
            found.push(super::filters::attrgetter(item, attribute, None)??);
        }
        items = found;
    }
    let mut out = String::new();
    for (idx, item) in items.iter().enumerate() {
        if idx > 0 {
            out.push_str(&joiner);
        }
        out.push_str(&format_value(item)?);
    }
    Ok(Value::from(out))
}

fn filter_string(value: Value) -> Result<Value, Error> {
    Ok(Value::from(format_value(&value)?))
}

fn filter_default(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("do_default", &args, &["default_value", "boolean"])?;
    let default = bound[0].clone().unwrap_or(Value::from(""));
    if value.is_undefined() || (opt_bool(&bound[1]) && !value.is_true()) {
        Ok(default)
    } else {
        Ok(value)
    }
}

/// Jinja2's `attr`: the attribute only, never the item; a dict, a list or a
/// string has no attribute a template can name.
fn filter_attr(value: Value, name: Value) -> Result<Value, Error> {
    let name = py_str(&name)?;
    if let Some(host) = value.downcast_object_ref::<super::value::HostValue>()
        && let Some(found) = host.0.attr(&name)?
    {
        return Ok(found);
    }
    Err(Error::new(
        ErrorKind::UndefinedError,
        format!(
            "{MISSING_TAG}{} has no attribute {}",
            super::value::str_repr(&super::value::py_type_name(&value)),
            super::value::str_repr(&name)
        ),
    ))
}

/// Jinja2's `filesizeformat`: decimal (kB, MB, ...) or binary (KiB, ...)
/// prefixes, one decimal.
fn filter_filesizeformat(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("do_filesizeformat", &args, &["binary"])?;
    let bytes = f64::try_from(value.clone()).map_err(|_| {
        type_error(format!(
            "float() argument must be a string or a real number, not '{}'",
            super::value::py_class_name(&value)
        ))
    })?;
    let binary = opt_bool(&bound[0]);
    let base: f64 = if binary { 1024.0 } else { 1000.0 };
    let prefixes: [&str; 8] = if binary {
        ["KiB", "MiB", "GiB", "TiB", "PiB", "EiB", "ZiB", "YiB"]
    } else {
        ["kB", "MB", "GB", "TB", "PB", "EB", "ZB", "YB"]
    };
    if bytes == 1.0 {
        return Ok(Value::from("1 Byte"));
    }
    if bytes < base {
        return Ok(Value::from(format!("{} Bytes", bytes as i64)));
    }
    let mut unit = base;
    for (idx, prefix) in prefixes.iter().enumerate() {
        unit = base.powi(idx as i32 + 2);
        if bytes < unit {
            return Ok(Value::from(format!("{:.1} {prefix}", base * bytes / unit)));
        }
    }
    Ok(Value::from(format!(
        "{:.1} {}",
        base * bytes / unit,
        prefixes[prefixes.len() - 1]
    )))
}

/// `urllib.parse.quote(text, safe)`, as Jinja2's `url_quote` calls it.
fn url_quote(text: &str, for_qs: bool) -> String {
    let safe: &[u8] = if for_qs { b"" } else { b"/" };
    let mut out = String::new();
    for &b in text.as_bytes() {
        if b.is_ascii_alphanumeric() || b"_.-~".contains(&b) || safe.contains(&b) {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    if for_qs { out.replace("%20", "+") } else { out }
}

fn filter_urlencode(value: Value) -> Result<Value, Error> {
    if value.kind() == ValueKind::String
        || !matches!(
            value.kind(),
            ValueKind::Map | ValueKind::Seq | ValueKind::Iterable
        )
    {
        return Ok(Value::from(url_quote(&py_str(&value)?, false)));
    }
    let pairs: Vec<(Value, Value)> = if value.kind() == ValueKind::Map {
        let keys: Vec<Value> = value.try_iter()?.collect();
        keys.into_iter()
            .map(|k| value.get_item(&k).map(|v| (k, v)))
            .collect::<Result<_, _>>()?
    } else {
        value
            .try_iter()?
            .map(|pair| Ok((pair.get_item_by_index(0)?, pair.get_item_by_index(1)?)))
            .collect::<Result<_, Error>>()?
    };
    let parts: Vec<String> = pairs
        .iter()
        .map(|(k, v)| {
            Ok(format!(
                "{}={}",
                url_quote(&py_str(k)?, true),
                url_quote(&py_str(v)?, true)
            ))
        })
        .collect::<Result<_, Error>>()?;
    Ok(Value::from(parts.join("&")))
}

fn filter_xmlattr(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("do_xmlattr", &args, &["autospace"])?;
    let autospace = bound[0].as_ref().is_none_or(Value::is_true);
    let mut items = Vec::new();
    for key in value.try_iter()? {
        let item = value.get_item(&key)?;
        if item.is_none() || item.is_undefined() {
            continue;
        }
        let key = py_str(&key)?;
        if key
            .chars()
            .any(|c| py_isspace(c) || matches!(c, '/' | '>' | '='))
        {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!(
                    "\u{1}ValueError:Invalid character in attribute name: {}",
                    super::value::str_repr(&key)
                ),
            ));
        }
        items.push(format!(
            "{}=\"{}\"",
            html_escape(&key),
            html_escape(&format_value(&item)?)
        ));
    }
    let mut rv = items.join(" ");
    if autospace && !rv.is_empty() {
        rv.insert(0, ' ');
    }
    Ok(Value::from_safe_string(rv))
}

/// Jinja2's `title`: every word start (after `-`, whitespace, `(`, `{`, `[`,
/// `<`) upper-cased, the rest of the word lower-cased.
fn filter_title(value: Value) -> Result<Value, Error> {
    let text = py_str(&value)?;
    let is_delim = |c: char| py_isspace(c) || matches!(c, '-' | '(' | '{' | '[' | '<');
    let mut out = String::with_capacity(text.len());
    let mut word = String::new();
    let flush = |word: &mut String, out: &mut String| {
        let mut chars = word.chars();
        if let Some(first) = chars.next() {
            out.push_str(&pystr::upper(first.encode_utf8(&mut [0; 4])));
            out.push_str(&pystr::lower(chars.as_str()));
        }
        word.clear();
    };
    for c in text.chars() {
        if is_delim(c) {
            flush(&mut word, &mut out);
            out.push(c);
        } else {
            word.push(c);
        }
    }
    flush(&mut word, &mut out);
    Ok(Value::from(out))
}

/// Python's `str.isspace()` of one character.
pub(crate) fn py_isspace(c: char) -> bool {
    pystr::is_space(c)
}

fn py_capitalize(text: &str) -> String {
    pystr::capitalize(text)
}

fn py_strip<'a>(text: &'a str, chars: Option<&str>, left: bool, right: bool) -> &'a str {
    let matches = |c: char| match chars {
        Some(set) => set.contains(c),
        None => py_isspace(c),
    };
    let mut out = text;
    if left {
        out = out.trim_start_matches(matches);
    }
    if right {
        out = out.trim_end_matches(matches);
    }
    out
}

fn filter_trim(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("trim", &args, &["chars"])?;
    let text = py_str(&value)?;
    let chars = match &bound[0] {
        Some(c) if !c.is_none() => Some(py_str(c)?),
        _ => None,
    };
    Ok(Value::from(py_strip(&text, chars.as_deref(), true, true)))
}

fn py_center(text: &str, width: i64, fill: char) -> String {
    let len = text.chars().count() as i64;
    if width <= len {
        return text.to_string();
    }
    let pad = width - len;
    let left = pad / 2 + (pad & width & 1);
    let right = pad - left;
    let mut out = String::new();
    out.extend(std::iter::repeat_n(fill, left as usize));
    out.push_str(text);
    out.extend(std::iter::repeat_n(fill, right as usize));
    out
}

fn filter_center(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("center", &args, &["width"])?;
    let width = match &bound[0] {
        Some(w) => int_of(w)?,
        None => CENTER_WIDTH,
    };
    Ok(Value::from(py_center(&py_str(&value)?, width, ' ')))
}

fn filter_wordcount(value: Value) -> Result<Value, Error> {
    let text = py_str(&value)?;
    let mut count = 0usize;
    let mut in_word = false;
    for c in text.chars() {
        let word_char = pystr::is_word(c);
        if word_char && !in_word {
            count += 1;
        }
        in_word = word_char;
    }
    Ok(Value::from(count))
}

fn filter_truncate(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("truncate", &args, &["length", "killwords", "end", "leeway"])?;
    let text = py_str(&value)?;
    let length = match &bound[0] {
        Some(v) => int_of(v)?,
        None => TRUNCATE_LENGTH,
    };
    let end = match &bound[2] {
        Some(v) => py_str(v)?,
        None => "...".to_string(),
    };
    let leeway = match &bound[3] {
        Some(v) if !v.is_none() => int_of(v)?.max(0) as usize,
        _ => TRUNCATE_LEEWAY,
    };
    let chars: Vec<char> = text.chars().collect();
    if (chars.len() as i64) <= length + leeway as i64 {
        return Ok(Value::from(text));
    }
    let cut = py_slice_end(chars.len(), length - end.chars().count() as i64);
    let head: String = chars[..cut].iter().collect();
    if opt_bool(&bound[1]) {
        return Ok(Value::from(head + &end));
    }
    let kept = match head.rfind(' ') {
        Some(idx) => head[..idx].to_string(),
        None => head,
    };
    Ok(Value::from(kept + &end))
}

/// The end index of Python's `s[:end]` for a sequence of `len` items.
fn py_slice_end(len: usize, end: i64) -> usize {
    if end < 0 {
        (len as i64 + end).max(0) as usize
    } else {
        (end as usize).min(len)
    }
}

/// Python's `str.splitlines()` (without the line ends).
pub(crate) fn py_splitlines(text: &str) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                lines.push(std::mem::take(&mut current));
            }
            '\n' | '\u{0b}' | '\u{0c}' | '\u{1c}' | '\u{1d}' | '\u{1e}' | '\u{85}' | '\u{2028}'
            | '\u{2029}' => lines.push(std::mem::take(&mut current)),
            c => current.push(c),
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn filter_indent(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("indent", &args, &["width", "first", "blank"])?;
    let indention = match &bound[0] {
        Some(w) if w.kind() == ValueKind::String => py_str(w)?,
        Some(w) => " ".repeat(int_of(w)?.max(0) as usize),
        None => " ".repeat(INDENT_WIDTH as usize),
    };
    let text = py_str(&value)? + "\n";
    let lines = py_splitlines(&text);
    let mut rv = if opt_bool(&bound[2]) {
        lines.join(&format!("\n{indention}"))
    } else {
        let mut iter = lines.into_iter();
        let mut rv = iter.next().unwrap_or_default();
        let rest: Vec<String> = iter
            .map(|line| {
                if line.is_empty() {
                    line
                } else {
                    format!("{indention}{line}")
                }
            })
            .collect();
        if !rest.is_empty() {
            rv.push('\n');
            rv.push_str(&rest.join("\n"));
        }
        rv
    };
    if opt_bool(&bound[1]) {
        rv = format!("{indention}{rv}");
    }
    Ok(Value::from(rv))
}

/// Python's `str.replace(old, new, count)`.
fn py_replace(text: &str, old: &str, new: &str, count: Option<i64>) -> String {
    match count {
        Some(n) if n >= 0 => text.replacen(old, new, n as usize),
        _ => {
            if old.is_empty() {
                let mut out = String::from(new);
                for c in text.chars() {
                    out.push(c);
                    out.push_str(new);
                }
                out
            } else {
                text.replace(old, new)
            }
        }
    }
}

fn filter_replace(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("replace", &args, &["old", "new", "count"])?;
    let (Some(old), Some(new)) = (&bound[0], &bound[1]) else {
        return Err(type_error(
            "do_replace() missing required positional arguments".to_string(),
        ));
    };
    let count = match &bound[2] {
        Some(c) if !c.is_none() => Some(int_of(c)?),
        _ => None,
    };
    Ok(Value::from(py_replace(
        &py_str(&value)?,
        &py_str(old)?,
        &py_str(new)?,
        count,
    )))
}

/// Python's `round(x, n)` of a float: the exact binary value rounded half to
/// even, as Rust's precision formatting rounds.
fn py_round(value: f64, digits: i64) -> f64 {
    if !value.is_finite() {
        return value;
    }
    if digits >= 0 {
        format!("{value:.*}", digits as usize)
            .parse()
            .unwrap_or(value)
    } else {
        let scale = 10f64.powi((-digits) as i32);
        (value / scale).round_ties_even() * scale
    }
}

fn filter_round(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("round", &args, &["precision", "method"])?;
    let precision = match &bound[0] {
        Some(p) => int_of(p)?,
        None => 0,
    };
    let method = match &bound[1] {
        Some(m) => py_str(m)?,
        None => "common".to_string(),
    };
    if !matches!(method.as_str(), "common" | "ceil" | "floor") {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "\u{1}FilterArgumentError:method must be common, ceil or floor",
        ));
    }
    if method == "common" && (value.is_integer() || value.kind() == ValueKind::Bool) {
        // round(int, n) keeps an int.
        return Ok(Value::from(int_of(&value)?));
    }
    let float = f64::try_from(value.clone()).map_err(|_| {
        type_error(format!(
            "type {} doesn't define __round__ method",
            super::value::py_class_name(&value)
        ))
    })?;
    let scale = 10f64.powi(precision as i32);
    let rounded = match method.as_str() {
        "common" => py_round(float, precision),
        "ceil" => (float * scale).ceil() / scale,
        _ => (float * scale).floor() / scale,
    };
    Ok(Value::from(rounded))
}

/// Python's `int(text, base)` of a string, `None` when it is not one.
fn parse_py_int(text: &str, base: u32) -> Option<i64> {
    let cleaned: String = text.trim_matches(py_isspace).replace('_', "");
    let (neg, digits) = match cleaned.strip_prefix('-') {
        Some(rest) => (true, rest),
        None => (false, cleaned.strip_prefix('+').unwrap_or(&cleaned)),
    };
    // `int(text, 0)` reads the base off the prefix; a base outside 2..=36 is a
    // ValueError (the caller's fallback).
    let (base, digits) = if base == 0 {
        let lower = digits.get(..2).map(str::to_ascii_lowercase);
        match lower.as_deref() {
            Some("0x") => (16, digits),
            Some("0o") => (8, digits),
            Some("0b") => (2, digits),
            _ if digits.len() > 1
                && digits.starts_with('0')
                && digits.bytes().any(|b| b != b'0') =>
            {
                return None;
            }
            _ => (10, digits),
        }
    } else if (2..=36).contains(&base) {
        (base, digits)
    } else {
        return None;
    };
    let digits = match base {
        16 => digits
            .strip_prefix("0x")
            .or_else(|| digits.strip_prefix("0X"))
            .unwrap_or(digits),
        8 => digits
            .strip_prefix("0o")
            .or_else(|| digits.strip_prefix("0O"))
            .unwrap_or(digits),
        2 => digits
            .strip_prefix("0b")
            .or_else(|| digits.strip_prefix("0B"))
            .unwrap_or(digits),
        _ => digits,
    };
    if digits.is_empty() {
        return None;
    }
    let parsed = i64::from_str_radix(digits, base).ok()?;
    Some(if neg { -parsed } else { parsed })
}

/// Python's `float(text)` of a string.
fn parse_py_float(text: &str) -> Option<f64> {
    let cleaned = text.trim_matches(py_isspace).to_lowercase();
    match cleaned.as_str() {
        "inf" | "+inf" | "infinity" | "+infinity" => Some(f64::INFINITY),
        "-inf" | "-infinity" => Some(f64::NEG_INFINITY),
        "nan" | "+nan" | "-nan" => Some(f64::NAN),
        other => other.replace('_', "").parse().ok(),
    }
}

fn filter_int(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("int", &args, &["default", "base"])?;
    let default = bound[0].clone().unwrap_or(Value::from(0));
    let base = match &bound[1] {
        Some(b) => int_of(b)? as u32,
        None => 10,
    };
    if let Some(text) = value.as_str() {
        if let Some(parsed) = parse_py_int(text, base) {
            return Ok(Value::from(parsed));
        }
        return Ok(match parse_py_float(text) {
            Some(f) if f.is_finite() => Value::from(f.trunc() as i64),
            _ => default,
        });
    }
    match value.kind() {
        ValueKind::Bool => Ok(Value::from(i64::from(value.is_true()))),
        ValueKind::Number if value.is_integer() => Ok(value),
        ValueKind::Number => match f64::try_from(value) {
            Ok(f) if f.is_finite() => Ok(Value::from(f.trunc() as i64)),
            _ => Ok(default),
        },
        _ => Ok(default),
    }
}

fn filter_float(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("float", &args, &["default"])?;
    let default = bound[0].clone().unwrap_or(Value::from(0.0));
    if let Some(text) = value.as_str() {
        return Ok(parse_py_float(text).map(Value::from).unwrap_or(default));
    }
    match value.kind() {
        ValueKind::Bool => Ok(Value::from(if value.is_true() { 1.0 } else { 0.0 })),
        ValueKind::Number => Ok(f64::try_from(value).map(Value::from).unwrap_or(default)),
        _ => Ok(default),
    }
}

/// `markupsafe.escape`.
fn html_escape(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '\'' => out.push_str("&#39;"),
            '"' => out.push_str("&#34;"),
            c => out.push(c),
        }
    }
    out
}

fn filter_escape(value: Value) -> Result<Value, Error> {
    if value.is_safe() {
        return Ok(value);
    }
    Ok(Value::from_safe_string(html_escape(&format_value(&value)?)))
}

/// Jinja2's `tojson`: `json.dumps(value, sort_keys=True)` with `<`, `>`,
/// `&` and `'` escaped for HTML.
fn filter_tojson(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let bound = bind("tojson", &args, &["indent"])?;
    let indent = match &bound[0] {
        Some(i) if !i.is_none() => Some(int_of(i)?.max(0) as usize),
        _ => None,
    };
    let mut out = String::new();
    write_json(&mut out, &value, indent, 0)?;
    let out = out
        .replace('<', "\\u003c")
        .replace('>', "\\u003e")
        .replace('&', "\\u0026")
        .replace('\'', "\\u0027");
    Ok(Value::from_safe_string(out))
}

fn json_str(out: &mut String, text: &str) {
    out.push('"');
    for c in text.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{8}' => out.push_str("\\b"),
            '\u{c}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 || (c as u32) > 0x7e => {
                let mut buf = [0u16; 2];
                for unit in c.encode_utf16(&mut buf) {
                    let _ = write!(out, "\\u{unit:04x}");
                }
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn json_key(key: &Value) -> Result<String, Error> {
    match key.kind() {
        ValueKind::String => Ok(key.as_str().unwrap_or_default().to_string()),
        ValueKind::None => Ok("null".to_string()),
        ValueKind::Bool => Ok(if key.is_true() { "true" } else { "false" }.to_string()),
        ValueKind::Number => py_str(key),
        _ => Err(type_error(format!(
            "keys must be str, int, float, bool or None, not {}",
            super::value::py_class_name(key)
        ))),
    }
}

fn write_json(
    out: &mut String,
    value: &Value,
    indent: Option<usize>,
    depth: usize,
) -> Result<(), Error> {
    // A template value may be the host's, so the walk stops by depth, not
    // by the stack, which it grows where it runs short.
    if depth >= crate::exec::stack::HOST_WALK_MAX_DEPTH {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            crate::exec::stack::TOO_DEEP,
        ));
    }
    crate::exec::stack::grow(|| write_json_level(out, value, indent, depth))
}

/// One level of [`write_json`].
fn write_json_level(
    out: &mut String,
    value: &Value,
    indent: Option<usize>,
    depth: usize,
) -> Result<(), Error> {
    let newline = |out: &mut String, depth: usize| {
        if let Some(width) = indent {
            out.push('\n');
            out.push_str(&" ".repeat(width * depth));
        }
    };
    let item_sep = if indent.is_some() { "," } else { ", " };
    match value.kind() {
        ValueKind::Undefined => {
            return Err(Error::new(ErrorKind::UndefinedError, "undefined value"));
        }
        ValueKind::None => out.push_str("null"),
        ValueKind::Bool => out.push_str(if value.is_true() { "true" } else { "false" }),
        ValueKind::Number if value.is_integer() => out.push_str(&value.to_string()),
        ValueKind::Number => {
            let f = f64::try_from(value.clone()).unwrap_or(f64::NAN);
            out.push_str(&if f.is_nan() {
                "NaN".to_string()
            } else if f.is_infinite() {
                if f > 0.0 { "Infinity" } else { "-Infinity" }.to_string()
            } else {
                float_repr(f)
            });
        }
        ValueKind::String => json_str(out, value.as_str().unwrap_or_default()),
        ValueKind::Map => {
            let mut pairs = Vec::new();
            for key in value.try_iter()? {
                let item = value.get_item(&key)?;
                pairs.push((json_key(&key)?, item));
            }
            pairs.sort_by(|a, b| a.0.cmp(&b.0));
            if pairs.is_empty() {
                out.push_str("{}");
                return Ok(());
            }
            out.push('{');
            for (idx, (key, item)) in pairs.iter().enumerate() {
                if idx > 0 {
                    out.push_str(item_sep);
                }
                newline(out, depth + 1);
                json_str(out, key);
                out.push_str(": ");
                write_json(out, item, indent, depth + 1)?;
            }
            newline(out, depth);
            out.push('}');
        }
        ValueKind::Seq | ValueKind::Iterable => {
            let items: Vec<Value> = value.try_iter()?.collect();
            if items.is_empty() {
                out.push_str("[]");
                return Ok(());
            }
            out.push('[');
            for (idx, item) in items.iter().enumerate() {
                if idx > 0 {
                    out.push_str(item_sep);
                }
                newline(out, depth + 1);
                write_json(out, item, indent, depth + 1)?;
            }
            newline(out, depth);
            out.push(']');
        }
        _ => {
            return Err(type_error(format!(
                "Object of type {} is not JSON serializable",
                super::value::py_class_name(value)
            )));
        }
    }
    Ok(())
}

/// Python's `%` formatting of `value` with `args` (Jinja2's `format`
/// filter): `%s`, `%r`, `%d`/`%i`, `%f`/`%F` with a precision, `%x`, `%%`.
fn filter_format(value: Value, args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let template = py_str(&value)?;
    let (positional, kwargs) = match args.last() {
        Some(last) if last.is_kwargs() => (&args[..args.len() - 1], Some(last.clone())),
        _ => (&args[..], None),
    };
    if kwargs.is_some() && !positional.is_empty() {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "\u{1}FilterArgumentError:can't handle positional and keyword arguments at the same time",
        ));
    }
    let mut out = String::new();
    let mut next = 0usize;
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        let mut key = None;
        if chars.peek() == Some(&'(') {
            chars.next();
            let mut name = String::new();
            for c in chars.by_ref() {
                if c == ')' {
                    break;
                }
                name.push(c);
            }
            key = Some(name);
        }
        let mut spec = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_ascii_digit() || matches!(c, '.' | '-' | '+' | ' ' | '#') {
                spec.push(c);
                chars.next();
            } else {
                break;
            }
        }
        let Some(conv) = chars.next() else {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                "\u{1}ValueError:incomplete format",
            ));
        };
        if conv == '%' {
            out.push('%');
            continue;
        }
        let arg = match (&key, &kwargs) {
            (Some(name), Some(kw)) => kw.get_attr(name)?,
            _ => {
                let arg = positional.get(next).cloned().ok_or_else(|| {
                    type_error("not enough arguments for format string".to_string())
                })?;
                next += 1;
                arg
            }
        };
        let precision = spec
            .split_once('.')
            .and_then(|(_, p)| p.parse::<usize>().ok());
        let width: usize = spec
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_start_matches(['-', '+', ' ', '#', '0'])
            .parse()
            .unwrap_or(0);
        let left = spec.starts_with('-');
        let zero = spec
            .trim_start_matches(['-', '+', ' ', '#'])
            .starts_with('0')
            && !left;
        let body = match conv {
            's' => format_value(&arg)?,
            'r' => py_repr(&arg)?,
            'd' | 'i' => match f64::try_from(arg.clone()) {
                _ if arg.is_integer() || arg.kind() == ValueKind::Bool => int_of(&arg)?.to_string(),
                Ok(f) => (f.trunc() as i64).to_string(),
                Err(_) => {
                    return Err(type_error(format!(
                        "%{conv} format: a real number is required, not {}",
                        super::value::py_class_name(&arg)
                    )));
                }
            },
            'f' | 'F' => {
                let f = f64::try_from(arg.clone())
                    .map_err(|_| type_error("must be real number".to_string()))?;
                format!("{f:.*}", precision.unwrap_or(6))
            }
            'x' => format!("{:x}", int_of(&arg)?),
            'X' => format!("{:X}", int_of(&arg)?),
            other => {
                return Err(Error::new(
                    ErrorKind::InvalidOperation,
                    format!("\u{1}ValueError:unsupported format character '{other}'"),
                ));
            }
        };
        let len = body.chars().count();
        if len >= width {
            out.push_str(&body);
        } else if left {
            out.push_str(&body);
            out.push_str(&" ".repeat(width - len));
        } else if zero && conv != 's' && conv != 'r' {
            let (sign, digits) = match body.strip_prefix('-') {
                Some(rest) => ("-", rest),
                None => ("", body.as_str()),
            };
            out.push_str(sign);
            out.push_str(&"0".repeat(width - len));
            out.push_str(digits);
        } else {
            out.push_str(&" ".repeat(width - len));
            out.push_str(&body);
        }
    }
    if kwargs.is_none() && next < positional.len() {
        return Err(type_error(
            "not all arguments converted during string formatting".to_string(),
        ));
    }
    Ok(Value::from(out))
}

/// The sandbox's `range()`: Python's range, refused above `MAX_RANGE` items.
fn py_range(args: Rest<ValueOrKwargs>) -> Result<Value, Error> {
    let args = args.into_values();
    let ints: Vec<i64> = args.iter().map(int_of).collect::<Result<_, _>>()?;
    let (start, stop, step) = match ints.as_slice() {
        [stop] => (0, *stop, 1),
        [start, stop] => (*start, *stop, 1),
        [start, stop, step] => (*start, *stop, *step),
        _ => {
            return Err(type_error(format!(
                "range expected at most 3 arguments, got {}",
                ints.len()
            )));
        }
    };
    if step == 0 {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            "\u{1}ValueError:range() arg 3 must not be zero",
        ));
    }
    let len = if step > 0 && start < stop {
        (stop - start - 1) / step + 1
    } else if step < 0 && start > stop {
        (start - stop - 1) / (-step) + 1
    } else {
        0
    };
    if len > SANDBOX_MAX_RANGE {
        return Err(Error::new(
            ErrorKind::InvalidOperation,
            format!(
                "{OVERFLOW_TAG}Range too big. The sandbox blocks ranges larger than MAX_RANGE ({SANDBOX_MAX_RANGE})."
            ),
        ));
    }
    Ok(Value::from(
        (0..len)
            .map(|i| Value::from(start + i * step))
            .collect::<Vec<_>>(),
    ))
}

/// Python methods of the engine's own values: what a dict, a string or a
/// list answers in the reference.
fn call_method(
    state: &mut State,
    value: &Value,
    method: &str,
    args: &[Value],
) -> Result<Value, Error> {
    // Jinja2 resolves `x.name(...)` as an attribute, which for a mapping
    // falls back to its item: a macro of an imported template, a callable
    // under a key. The engine calls an item itself when the callback leaves
    // the method unknown.
    if value.kind() == ValueKind::Map && value.get_attr(method).is_ok_and(|v| !v.is_undefined()) {
        return Err(Error::from(ErrorKind::UnknownMethod));
    }
    match known_method(state, value, method, args) {
        Err(err) if err.kind() == ErrorKind::UnknownMethod => {
            if value.is_undefined() {
                return Err(Error::new(ErrorKind::UndefinedError, UNDEFINED_RECEIVER));
            }
            // Jinja2 looks the method up as an attribute, finds an
            // undefined and fails calling it.
            Err(Error::new(
                ErrorKind::UndefinedError,
                format!(
                    "{MISSING_TAG}{} has no attribute {}",
                    super::value::str_repr(&super::value::py_type_name(value)),
                    super::value::str_repr(method)
                ),
            ))
        }
        other => other,
    }
}

fn known_method(
    _state: &mut State,
    value: &Value,
    method: &str,
    args: &[Value],
) -> Result<Value, Error> {
    match value.kind() {
        ValueKind::Map => {
            let keys: Vec<Value> = value.try_iter()?.collect();
            let pairs = keys
                .iter()
                .map(|k| (k.clone(), value.get_item(k).unwrap_or_default()));
            dict_method(
                pairs,
                |key| value.get_item(key).ok().filter(|v| !v.is_undefined()),
                method,
                args,
            )
        }
        ValueKind::String => str_method(value.as_str().unwrap_or_default(), method, args),
        ValueKind::Seq => {
            let items: Vec<Value> = value.try_iter()?.collect();
            let tuple = value.is_tuple();
            match (method, args) {
                ("count", [needle]) => {
                    Ok(Value::from(items.iter().filter(|v| *v == needle).count()))
                }
                ("index", [needle]) => items
                    .iter()
                    .position(|v| v == needle)
                    .map(Value::from)
                    .ok_or_else(|| {
                        Error::new(
                            ErrorKind::InvalidOperation,
                            format!(
                                "\u{1}ValueError:{}",
                                not_in_sequence(needle, tuple, python_minor())
                            ),
                        )
                    }),
                _ => Err(Error::from(ErrorKind::UnknownMethod)),
            }
        }
        _ => Err(Error::from(ErrorKind::UnknownMethod)),
    }
}

/// The `ValueError` of `seq.index(needle)` when `needle` is not there, as
/// CPython `3.<minor>` words it (3.14 words a list as a tuple was).
fn not_in_sequence(needle: &Value, tuple: bool, minor: u32) -> String {
    if tuple {
        "tuple.index(x): x not in tuple".to_string()
    } else if minor >= 14 {
        "list.index(x): x not in list".to_string()
    } else {
        format!("{} is not in list", py_repr(needle).unwrap_or_default())
    }
}

fn str_arg(args: &[Value], idx: usize) -> Result<Option<String>, Error> {
    match args.get(idx) {
        Some(v) if v.is_none() => Ok(None),
        Some(v) if v.kind() == ValueKind::String => {
            Ok(Some(v.as_str().unwrap_or_default().to_string()))
        }
        Some(v) => Err(type_error(format!(
            "must be str or None, not {}",
            super::value::py_class_name(v)
        ))),
        None => Ok(None),
    }
}

/// Python's `str.split(sep, maxsplit)`.
fn py_split(text: &str, sep: Option<&str>, maxsplit: i64) -> Vec<String> {
    let limit = if maxsplit < 0 {
        usize::MAX
    } else {
        maxsplit as usize
    };
    match sep {
        Some(sep) => {
            let mut out = Vec::new();
            let mut rest = text;
            while out.len() < limit {
                match rest.find(sep) {
                    Some(idx) => {
                        out.push(rest[..idx].to_string());
                        rest = &rest[idx + sep.len()..];
                    }
                    None => break,
                }
            }
            out.push(rest.to_string());
            out
        }
        None => {
            let mut out = Vec::new();
            let mut rest = text.trim_start_matches(py_isspace);
            while !rest.is_empty() {
                if out.len() == limit {
                    out.push(rest.to_string());
                    return out;
                }
                let end = rest.find(py_isspace).unwrap_or(rest.len());
                out.push(rest[..end].to_string());
                rest = rest[end..].trim_start_matches(py_isspace);
            }
            out
        }
    }
}

/// `TypeError` of a `str` method called with fewer than `least` arguments,
/// as CPython `3.<minor>` words it: 3.13 moved `count`, `find`, `index`,
/// `startswith` and `endswith` to Argument Clinic and `replace` off it.
fn too_few_str_args(method: &str, least: usize, given: usize, minor: u32) -> Error {
    let plural = if least == 1 { "argument" } else { "arguments" };
    type_error(match (method, minor >= 13) {
        ("replace", false) => format!("replace expected at least {least} {plural}, got {given}"),
        ("replace", true) => {
            format!("replace() takes at least {least} positional {plural} ({given} given)")
        }
        (_, false) => format!("{method}() takes at least {least} {plural} ({given} given)"),
        (_, true) => format!("{method} expected at least {least} {plural}, got {given}"),
    })
}

/// The substring argument of `str.count` / `find` / `index`, as CPython
/// `3.<minor>` checks it: 3.12 reads the slice bounds first and words a
/// non-str substring "must be str, not <type>"; 3.13 names the method and
/// the argument and spells the type of `None` as `None`.
fn needle_arg(method: &str, args: &[Value], minor: u32) -> Result<String, Error> {
    let Some(needle) = args.first() else {
        return Err(too_few_str_args(method, 1, 0, minor));
    };
    let bad_bound = args[1..]
        .iter()
        .take(2)
        .any(|b| !(b.is_none() || b.is_integer() || b.kind() == ValueKind::Bool));
    if minor < 13 && bad_bound {
        return Err(type_error(
            "slice indices must be integers or None or have an __index__ method".to_string(),
        ));
    }
    if needle.kind() == ValueKind::String {
        if bad_bound {
            return Err(type_error(
                "slice indices must be integers or None or have an __index__ method".to_string(),
            ));
        }
        return Ok(needle.as_str().unwrap_or_default().to_string());
    }
    Err(type_error(if minor >= 13 {
        let name = if needle.is_none() {
            "None".to_string()
        } else {
            super::value::py_class_name(needle)
        };
        format!("{method}() argument 1 must be str, not {name}")
    } else {
        format!("must be str, not {}", super::value::py_class_name(needle))
    }))
}

fn str_method(text: &str, method: &str, args: &[Value]) -> Result<Value, Error> {
    let strings =
        |items: Vec<String>| Value::from(items.into_iter().map(Value::from).collect::<Vec<_>>());
    let minor = python_minor();
    let affix = |idx: usize| -> Result<Vec<String>, Error> {
        match args.get(idx) {
            Some(v) if v.is_tuple() => v.try_iter()?.map(|p| py_str(&p)).collect(),
            Some(v) if v.kind() == ValueKind::String => Ok(vec![py_str(v)?]),
            Some(v) => Err(type_error(format!(
                "{method} first arg must be str or a tuple of str, not {}",
                super::value::py_class_name(v)
            ))),
            None => Err(too_few_str_args(method, 1, 0, minor)),
        }
    };
    let rv = match method {
        "format" => Value::from(format_str(text, args)?),
        "format_map" => Value::from(format_map_str(text, args)?),
        "upper" => Value::from(pystr::upper(text)),
        "lower" => Value::from(pystr::lower(text)),
        "casefold" => Value::from(pystr::casefold(text)),
        "strip" => Value::from(py_strip(text, str_arg(args, 0)?.as_deref(), true, true)),
        "lstrip" => Value::from(py_strip(text, str_arg(args, 0)?.as_deref(), true, false)),
        "rstrip" => Value::from(py_strip(text, str_arg(args, 0)?.as_deref(), false, true)),
        "startswith" => Value::from(affix(0)?.iter().any(|p| text.starts_with(p.as_str()))),
        "endswith" => Value::from(affix(0)?.iter().any(|p| text.ends_with(p.as_str()))),
        "replace" => {
            if args.len() < 2 {
                return Err(too_few_str_args("replace", 2, args.len(), minor));
            }
            let mut pair = [String::new(), String::new()];
            for (index, arg) in args[..2].iter().enumerate() {
                let Some(text) = arg.as_str().filter(|_| arg.kind() == ValueKind::String) else {
                    return Err(type_error(format!(
                        "replace() argument {} must be str, not {}",
                        index + 1,
                        super::value::py_class_name(arg)
                    )));
                };
                pair[index] = text.to_string();
            }
            let [old, new] = pair;
            let count = match args.get(2) {
                Some(c) => Some(int_of(c)?),
                None => None,
            };
            Value::from(py_replace(text, &old, &new, count))
        }
        "split" => {
            let maxsplit = match args.get(1) {
                Some(m) => int_of(m)?,
                None => -1,
            };
            let sep = str_arg(args, 0)?;
            if sep.as_deref() == Some("") {
                return Err(Error::new(
                    ErrorKind::InvalidOperation,
                    "\u{1}ValueError:empty separator",
                ));
            }
            strings(py_split(text, sep.as_deref(), maxsplit))
        }
        "splitlines" => strings(py_splitlines(text)),
        "join" => {
            let Some(items) = args.first() else {
                return Err(type_error(
                    "str.join() takes exactly one argument (0 given)".to_string(),
                ));
            };
            let mut parts = Vec::new();
            for (idx, item) in py_iter(items)?.into_iter().enumerate() {
                let Some(part) = item.as_str() else {
                    return Err(type_error(format!(
                        "sequence item {idx}: expected str instance, {} found",
                        super::value::py_class_name(&item)
                    )));
                };
                parts.push(part.to_string());
            }
            Value::from(parts.join(text))
        }
        "title" => Value::from(pystr::title(text)),
        "capitalize" => Value::from(py_capitalize(text)),
        "count" => {
            let needle = needle_arg(method, args, minor)?;
            Value::from(if needle.is_empty() {
                text.chars().count() + 1
            } else {
                text.matches(needle.as_str()).count()
            })
        }
        "find" | "index" => {
            let needle = needle_arg(method, args, minor)?;
            match text.find(needle.as_str()) {
                Some(idx) => Value::from(text[..idx].chars().count()),
                None if method == "find" => Value::from(-1),
                None => {
                    return Err(Error::new(
                        ErrorKind::InvalidOperation,
                        "\u{1}ValueError:substring not found",
                    ));
                }
            }
        }
        "isdigit" => Value::from(pystr::str_all(text, pystr::is_str_digit)),
        "isnumeric" => Value::from(pystr::str_all(text, pystr::is_numeric)),
        "isdecimal" => Value::from(pystr::str_all(text, pystr::is_decimal)),
        "isalpha" => Value::from(pystr::str_is_alpha(text)),
        "isalnum" => Value::from(pystr::str_all(text, pystr::is_alnum)),
        "isspace" => Value::from(pystr::str_all(text, pystr::is_space)),
        "islower" => Value::from(pystr::str_is_lower(text)),
        "isupper" => Value::from(pystr::str_is_upper(text)),
        "center" | "ljust" | "rjust" => {
            let width = match args.first() {
                Some(w) => int_of(w)?,
                None => {
                    return Err(type_error(format!(
                        "{method}() takes at least 1 argument (0 given)"
                    )));
                }
            };
            let fill = str_arg(args, 1)?
                .and_then(|f| f.chars().next())
                .unwrap_or(' ');
            let len = text.chars().count() as i64;
            let pad = (width - len).max(0) as usize;
            match method {
                "center" => Value::from(py_center(text, width, fill)),
                "ljust" => Value::from(format!("{text}{}", fill.to_string().repeat(pad))),
                _ => Value::from(format!("{}{text}", fill.to_string().repeat(pad))),
            }
        }
        "zfill" => {
            let width = int_of(args.first().unwrap_or(&Value::from(0)))?;
            let len = text.chars().count() as i64;
            let pad = (width - len).max(0) as usize;
            let (sign, digits) = match text.chars().next() {
                Some(c @ ('-' | '+')) => (c.to_string(), &text[1..]),
                _ => (String::new(), text),
            };
            Value::from(format!("{sign}{}{digits}", "0".repeat(pad)))
        }
        _ => return Err(Error::from(ErrorKind::UnknownMethod)),
    };
    Ok(rv)
}

/// A tuple value, as the context of a render holds one.
pub fn tuple(values: Vec<Value>) -> Value {
    Value::from_object(Tuple::new(values))
}

/// A dict value in the given order.
pub fn dict<K: Into<Value>, V: Into<Value>>(pairs: impl IntoIterator<Item = (K, V)>) -> Value {
    pairs.into_iter().collect::<OrderedMap>().into_value()
}

/// Python's `str.format` (as the sandbox's formatter runs it): `{}`, `{0}`,
/// `{name}`, `{name.attr}`, `{0[key]}`, `!r` / `!s`, and a spec of
/// `[[fill]align][sign][0][width][.precision][type]` for `s`, `d`, `f`, `%`.
pub fn format_str(text: &str, args: &[Value]) -> Result<String, Error> {
    let (positional, kwargs) = match args.last() {
        Some(last) if last.is_kwargs() => (&args[..args.len() - 1], Some(last)),
        _ => (args, None),
    };
    format_fields(text, positional, kwargs.map(Named::Kwargs))
}

/// Python's `str.format_map(mapping)` as the sandbox's formatter runs it:
/// a named field is `mapping[name]`.
pub fn format_map_str(text: &str, args: &[Value]) -> Result<String, Error> {
    if args.last().is_some_and(Value::is_kwargs) {
        return Err(type_error(
            "format_map() takes no keyword arguments".to_string(),
        ));
    }
    if args.len() != 1 {
        return Err(type_error(format!(
            "format_map() takes exactly one argument ({} given)",
            args.len()
        )));
    }
    format_fields(text, &[], Some(Named::Mapping(&args[0])))
}

/// Where a named replacement field is looked up.
#[derive(Clone, Copy)]
enum Named<'a> {
    /// The keyword arguments of `str.format`.
    Kwargs(&'a Value),
    /// The mapping of `str.format_map`.
    Mapping(&'a Value),
}

/// A replacement field on its way down its `.attr` / `[key]` chain.
enum Field {
    Value(Value),
    /// The undefined the sandbox hands back for an unsafe attribute: using it
    /// raises `SecurityError` with this message.
    Unsafe(String),
}

fn unsafe_attribute(name: &str, class: &str) -> String {
    format!(
        "access to attribute {} of {} object is unsafe.",
        super::value::str_repr(name),
        super::value::str_repr(class)
    )
}

fn security(message: &str) -> Error {
    Error::new(
        ErrorKind::UndefinedError,
        format!("{SECURITY_TAG}{message}"),
    )
}

/// The `UndefinedError` formatting the undefined the sandbox's lookup of
/// `key` on `value` hands back raises: `'str object' has no attribute 'x'`,
/// `'list object' has no element 5`.
fn missing_field(value: &Value, key: &Value) -> Error {
    let what = match key.as_str() {
        Some(name) => format!("attribute {}", super::value::str_repr(name)),
        None => format!("element {key}"),
    };
    Error::new(
        ErrorKind::UndefinedError,
        format!(
            "{MISSING_TAG}{} has no {what}",
            super::value::str_repr(&super::value::py_type_name(value)),
        ),
    )
}

/// `SandboxedFormatter.get_field` over one field's chain. The sandbox does not
/// stop at an unsafe attribute: it goes on with an undefined, which fails on
/// the first lookup it cannot answer or when it is formatted.
fn field_chain(value: Value, mut rest: &str) -> Result<Field, Error> {
    let value_error =
        |m: &str| Error::new(ErrorKind::InvalidOperation, format!("\u{1}ValueError:{m}"));
    let found = |next: Value| match next.downcast_object_ref::<Invalid>() {
        Some(invalid) => Field::Unsafe(invalid.message.clone()),
        None => Field::Value(next),
    };
    let mut field = Field::Value(value);
    while !rest.is_empty() {
        if let Some(after) = rest.strip_prefix('.') {
            let end = after.find(['.', '[']).unwrap_or(after.len());
            let name = &after[..end];
            rest = &after[end..];
            field = match field {
                Field::Unsafe(message) => {
                    if super::value::STRICT_UNDEFINED_ATTRIBUTES.contains(&name) {
                        Field::Unsafe(unsafe_attribute(name, "StrictUndefined"))
                    } else {
                        return Err(security(&message));
                    }
                }
                Field::Value(current) => {
                    let host = current
                        .downcast_object_ref::<super::value::HostValue>()
                        .is_some();
                    if !host && name.starts_with('_') {
                        Field::Unsafe(unsafe_attribute(
                            name,
                            &super::value::py_class_name(&current),
                        ))
                    } else {
                        let next = current.get_attr(name)?;
                        if next.is_undefined() {
                            return Err(missing_field(&current, &Value::from(name)));
                        }
                        found(next)
                    }
                }
            };
        } else if let Some(after) = rest.strip_prefix('[') {
            let end = after
                .find(']')
                .ok_or_else(|| value_error("Missing ']' in format string"))?;
            let key = &after[..end];
            rest = &after[end + 1..];
            field = match field {
                Field::Unsafe(message) => return Err(security(&message)),
                Field::Value(current) => {
                    let key = match key.parse::<i64>() {
                        Ok(i) => Value::from(i),
                        Err(_) => Value::from(key),
                    };
                    let next = current.get_item(&key)?;
                    if next.is_undefined() {
                        return Err(missing_field(&current, &key));
                    }
                    found(next)
                }
            };
        } else {
            break;
        }
    }
    Ok(field)
}

fn format_fields(
    text: &str,
    positional: &[Value],
    named: Option<Named<'_>>,
) -> Result<String, Error> {
    let value_error =
        |m: &str| Error::new(ErrorKind::InvalidOperation, format!("\u{1}ValueError:{m}"));
    let mut out = String::new();
    let mut auto = 0usize;
    let mut chars = text.chars().peekable();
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
            '}' => return Err(value_error("Single '}' encountered in format string")),
            '{' => {
                let mut field = String::new();
                let mut closed = false;
                for c in chars.by_ref() {
                    if c == '}' {
                        closed = true;
                        break;
                    }
                    field.push(c);
                }
                if !closed {
                    return Err(value_error("expected '}' before end of string"));
                }
                let (field, spec) = match field.split_once(':') {
                    Some((f, s)) => (f.to_string(), s.to_string()),
                    None => (field, String::new()),
                };
                let (field, conversion) = match field.split_once('!') {
                    Some((f, c)) => (f.to_string(), Some(c.to_string())),
                    None => (field, None),
                };
                let head_end = field.find(['.', '[']).unwrap_or(field.len());
                let (head, rest) = field.split_at(head_end);
                let value = if head.is_empty() {
                    let v = positional.get(auto).cloned().ok_or_else(|| {
                        Error::new(
                            ErrorKind::InvalidOperation,
                            format!("\u{1}IndexError:Replacement index {auto} out of range for positional args tuple"),
                        )
                    })?;
                    auto += 1;
                    v
                } else if let Ok(idx) = head.parse::<usize>() {
                    positional.get(idx).cloned().ok_or_else(|| {
                        Error::new(
                            ErrorKind::InvalidOperation,
                            format!("\u{1}IndexError:Replacement index {idx} out of range for positional args tuple"),
                        )
                    })?
                } else {
                    let found = match named {
                        Some(Named::Kwargs(kw)) => Some(kw.get_attr(head)?),
                        Some(Named::Mapping(map)) => Some(map.get_item(&Value::from(head))?),
                        None => None,
                    }
                    .filter(|v| !v.is_undefined());
                    found.ok_or_else(|| {
                        Error::new(
                            ErrorKind::InvalidOperation,
                            format!("\u{1}KeyError:{}", super::value::str_repr(head)),
                        )
                    })?
                };
                let value = match (field_chain(value, rest)?, conversion.as_deref()) {
                    // `repr()` of an undefined is `Undefined`; `str()` and
                    // `format()` of one raise.
                    (Field::Unsafe(_), Some("r")) => Value::from("Undefined"),
                    (Field::Unsafe(message), None | Some("s")) => return Err(security(&message)),
                    (Field::Value(value), Some("r")) => Value::from(py_repr(&value)?),
                    (Field::Value(value), Some("s")) => Value::from(py_str(&value)?),
                    (_, Some(other)) => {
                        return Err(value_error(&format!(
                            "Unknown conversion specifier {other}"
                        )));
                    }
                    (Field::Value(value), None) => value,
                };
                out.push_str(&format_spec(&value, &spec)?);
            }
            c => out.push(c),
        }
    }
    Ok(out)
}

/// Python's `format(value, spec)` for the common specs.
fn format_spec(value: &Value, spec: &str) -> Result<String, Error> {
    if spec.is_empty() {
        return format_value(value);
    }
    let chars: Vec<char> = spec.chars().collect();
    let mut idx = 0;
    let mut fill = ' ';
    let mut align = None;
    if chars.len() >= 2 && matches!(chars[1], '<' | '>' | '^' | '=') {
        fill = chars[0];
        align = Some(chars[1]);
        idx = 2;
    } else if !chars.is_empty() && matches!(chars[0], '<' | '>' | '^' | '=') {
        align = Some(chars[0]);
        idx = 1;
    }
    let mut sign = None;
    if idx < chars.len() && matches!(chars[idx], '+' | '-' | ' ') {
        sign = Some(chars[idx]);
        idx += 1;
    }
    if idx < chars.len() && chars[idx] == '0' {
        if align.is_none() {
            fill = '0';
            align = Some('=');
        }
        idx += 1;
    }
    let mut width = String::new();
    while idx < chars.len() && chars[idx].is_ascii_digit() {
        width.push(chars[idx]);
        idx += 1;
    }
    let mut grouping = None;
    if idx < chars.len() && matches!(chars[idx], ',' | '_') {
        grouping = Some(chars[idx]);
        idx += 1;
    }
    let mut precision = None;
    if idx < chars.len() && chars[idx] == '.' {
        idx += 1;
        let mut p = String::new();
        while idx < chars.len() && chars[idx].is_ascii_digit() {
            p.push(chars[idx]);
            idx += 1;
        }
        precision = p.parse::<usize>().ok();
    }
    let kind = chars.get(idx).copied();
    let is_number = value.kind() == ValueKind::Number || value.kind() == ValueKind::Bool;
    let mut body = match kind {
        Some('d') => int_of(value)?.to_string(),
        Some('f' | 'F') => format!(
            "{:.*}",
            precision.unwrap_or(6),
            f64::try_from(value.clone()).unwrap_or(f64::NAN)
        ),
        Some('%') => format!(
            "{:.*}%",
            precision.unwrap_or(6),
            f64::try_from(value.clone()).unwrap_or(f64::NAN) * 100.0
        ),
        Some('s') | None if !is_number => {
            let text = format_value(value)?;
            match precision {
                Some(p) => text.chars().take(p).collect(),
                None => text,
            }
        }
        None => match precision {
            Some(p) if !value.is_integer() => {
                let f = f64::try_from(value.clone()).unwrap_or(f64::NAN);
                let formatted = format!("{:.*e}", p.saturating_sub(1), f);
                let parsed: f64 = formatted.parse().unwrap_or(f);
                super::value::float_repr(parsed)
            }
            _ => format_value(value)?,
        },
        Some(other) => {
            return Err(Error::new(
                ErrorKind::InvalidOperation,
                format!(
                    "\u{1}ValueError:Unknown format code '{other}' for object of type '{}'",
                    super::value::py_class_name(value)
                ),
            ));
        }
    };
    if let Some(sep) = grouping {
        let (neg, digits) = match body.strip_prefix('-') {
            Some(rest) => (true, rest.to_string()),
            None => (false, body.clone()),
        };
        let (int_part, frac) = match digits.split_once('.') {
            Some((i, f)) => (i.to_string(), format!(".{f}")),
            None => (digits, String::new()),
        };
        let mut grouped = String::new();
        for (i, c) in int_part.chars().enumerate() {
            if i > 0 && (int_part.len() - i) % 3 == 0 {
                grouped.push(sep);
            }
            grouped.push(c);
        }
        body = format!("{}{grouped}{frac}", if neg { "-" } else { "" });
    }
    if is_number && !body.starts_with('-') {
        match sign {
            Some('+') => body.insert(0, '+'),
            Some(' ') => body.insert(0, ' '),
            _ => {}
        }
    }
    let width: usize = width.parse().unwrap_or(0);
    let len = body.chars().count();
    if len >= width {
        return Ok(body);
    }
    let pad = width - len;
    let fill_str = |n: usize| fill.to_string().repeat(n);
    let align = align.unwrap_or(if is_number { '>' } else { '<' });
    Ok(match align {
        '<' => format!("{body}{}", fill_str(pad)),
        '>' => format!("{}{body}", fill_str(pad)),
        '^' => format!("{}{body}{}", fill_str(pad / 2), fill_str(pad - pad / 2)),
        _ => {
            let (sign_part, digits) = match body.chars().next() {
                Some(c @ ('-' | '+' | ' ')) => (c.to_string(), body[1..].to_string()),
                _ => (String::new(), body.clone()),
            };
            format!("{sign_part}{}{digits}", fill_str(pad))
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn render(source: &str, ctx: Value) -> Result<String, Error> {
        environment().render_str(source, ctx)
    }

    fn message(err: Error) -> String {
        let detail = err.detail().unwrap_or_default();
        detail
            .strip_prefix("\u{1}TypeError:")
            .unwrap_or(detail)
            .to_string()
    }

    /// `int(text, base)` with a base outside 2..=36 is a ValueError the
    /// filter falls back from, not a panic; base 0 reads the prefix.
    #[test]
    fn int_filter_takes_any_base_as_python_does() {
        assert_eq!(
            render("{{ 'abc'|int(2, true) }}", Value::from(())).unwrap(),
            "2"
        );
        assert_eq!(
            render("{{ '7'|int(0, 40) }}", Value::from(())).unwrap(),
            "7"
        );
        assert_eq!(
            render("{{ '7'|int(0, -1) }}", Value::from(())).unwrap(),
            "7"
        );
        assert_eq!(
            render("{{ '0x1f'|int(0, 0) }}", Value::from(())).unwrap(),
            "31"
        );
        assert_eq!(
            render("{{ '0b11'|int(base=0) }}", Value::from(())).unwrap(),
            "3"
        );
        assert_eq!(
            render("{{ '010'|int(5, 0) }}", Value::from(())).unwrap(),
            "10"
        );
        assert_eq!(render("{{ '0'|int(5, 0) }}", Value::from(())).unwrap(), "0");
    }

    #[test]
    fn str_method_argument_errors_are_worded_as_each_interpreter_words_them() {
        let text = |v: &str| Value::from(v);
        assert_eq!(
            message(too_few_str_args("count", 1, 0, 12)),
            "count() takes at least 1 argument (0 given)"
        );
        assert_eq!(
            message(too_few_str_args("count", 1, 0, 13)),
            "count expected at least 1 argument, got 0"
        );
        assert_eq!(
            message(too_few_str_args("replace", 2, 1, 12)),
            "replace expected at least 2 arguments, got 1"
        );
        assert_eq!(
            message(too_few_str_args("replace", 2, 1, 14)),
            "replace() takes at least 2 positional arguments (1 given)"
        );
        let none = [Value::from(())];
        assert_eq!(
            message(needle_arg("find", &none, 12).unwrap_err()),
            "must be str, not NoneType"
        );
        assert_eq!(
            message(needle_arg("find", &none, 13).unwrap_err()),
            "find() argument 1 must be str, not None"
        );
        let int_and_bad_bound = [Value::from(1), text("x")];
        assert_eq!(
            message(needle_arg("count", &int_and_bad_bound, 12).unwrap_err()),
            "slice indices must be integers or None or have an __index__ method"
        );
        assert_eq!(
            message(needle_arg("count", &int_and_bad_bound, 14).unwrap_err()),
            "count() argument 1 must be str, not int"
        );
        assert_eq!(
            needle_arg("index", &[text("a"), Value::from(1)], 14).unwrap(),
            "a"
        );
        assert_eq!(
            not_in_sequence(&Value::from(9), false, 13),
            "9 is not in list"
        );
        assert_eq!(
            not_in_sequence(&Value::from(9), false, 14),
            "list.index(x): x not in list"
        );
        assert_eq!(
            not_in_sequence(&Value::from(9), true, 12),
            "tuple.index(x): x not in tuple"
        );
    }

    #[test]
    fn python_rounding_is_half_to_even_on_the_exact_value() {
        assert_eq!(py_round(2.5, 0), 2.0);
        assert_eq!(py_round(3.5, 0), 4.0);
        assert_eq!(py_round(2.675, 2), 2.67);
        assert_eq!(py_round(-0.5, 0), -0.0);
        assert_eq!(py_round(1234.5, -2), 1200.0);
    }

    #[test]
    fn str_split_and_splitlines_follow_python() {
        assert_eq!(py_split("  a  b\tc ", None, -1), ["a", "b", "c"]);
        assert_eq!(py_split("a,b,,c", Some(","), -1), ["a", "b", "", "c"]);
        assert_eq!(py_split("a b c", Some(" "), 1), ["a", "b c"]);
        assert_eq!(py_split("a b  c", None, 1), ["a", "b  c"]);
        assert_eq!(
            py_splitlines("a\r\nb\rc\n\nd\u{2028}e\n"),
            ["a", "b", "c", "", "d", "e"]
        );
    }

    #[test]
    fn str_format_takes_fields_conversions_and_specs() {
        let args = [Value::from("x"), Value::from(1.256), Value::from(42)];
        assert_eq!(format_str("{} {}", &args).unwrap(), "x 1.256");
        assert_eq!(
            format_str("{2:>5}|{0!r}|{1:.2f}|{{}}", &args).unwrap(),
            "   42|'x'|1.26|{}"
        );
        assert_eq!(
            format_str("{2:05d}|{2:,}|{0:^5}", &args).unwrap(),
            "00042|42|  x  "
        );
        assert!(format_str("{5}", &args).is_err());
        assert!(format_str("{", &args).is_err());
    }

    #[test]
    fn format_map_takes_one_mapping_and_no_keywords() {
        let map = dict([("a", Value::from(1)), ("b", Value::from("x"))]);
        assert_eq!(
            format_map_str("{a}-{b}", std::slice::from_ref(&map)).unwrap(),
            "1-x"
        );
        for args in [vec![], vec![map.clone(), map]] {
            let err = format_map_str("{a}", &args).unwrap_err();
            assert!(
                err.detail()
                    .unwrap()
                    .starts_with(super::super::value::TYPE_ERROR_TAG)
            );
        }
    }

    #[test]
    fn a_format_chain_goes_on_through_the_sandbox_undefined() {
        let args = [Value::from("x")];
        let detail = |source: &str| {
            format_str(source, &args)
                .unwrap_err()
                .detail()
                .unwrap()
                .to_string()
        };
        assert_eq!(
            detail("{0.__class__}"),
            format!("{SECURITY_TAG}access to attribute '__class__' of 'str' object is unsafe.")
        );
        // The undefined the sandbox hands back has an `__init__` of its own,
        // which it refuses in turn; a lookup it cannot answer raises the last
        // refusal.
        assert_eq!(
            detail("{0.__class__.__init__.__globals__[k]}"),
            format!(
                "{SECURITY_TAG}access to attribute '__init__' of 'StrictUndefined' object is unsafe."
            )
        );
        assert_eq!(format_str("{0.__class__!r}", &args).unwrap(), "Undefined");
    }

    #[test]
    fn the_sandbox_bounds_range() {
        assert_eq!(
            render("{{ range(3)|list }}", Value::from(())).unwrap(),
            "[0, 1, 2]"
        );
        let err = render("{{ range(100001)|length }}", Value::from(())).unwrap_err();
        assert!(err.detail().unwrap().starts_with(OVERFLOW_TAG));
    }

    #[test]
    fn engine_only_names_are_gone() {
        for source in ["{{ 'a b'|split }}", "{{ debug() }}", "{{ 1 is int }}"] {
            assert!(render(source, Value::from(())).is_err(), "{source}");
        }
    }

    #[test]
    fn printing_is_python_str() {
        let out = render(
            "{{ x }}|{{ y }}|{{ z }}|{{ [x, y, z, 'q'] }}",
            dict([
                ("x", Value::from(1e16)),
                ("y", Value::from(())),
                ("z", Value::from(true)),
            ]),
        )
        .unwrap();
        assert_eq!(out, "1e+16|None|True|[1e+16, None, True, 'q']");
    }
}
