// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Values of a render context with the semantics of the Python objects the
//! reference passes to Jinja2.
//!
//! The reference renders with Python's `str()` (`{{ x }}`, `join`,
//! `string`), compares and iterates Python dicts in insertion order and calls
//! Python methods (`d.items()`, `d.get(k, default)`). The engine's own values
//! cover strings, numbers, booleans, `None`, lists and tuples; this module adds
//! what they lack:
//!
//! * [`OrderedMap`] — a dict: insertion order, `.items()` / `.keys()` /
//!   `.values()` / `.get()`, rendered as `{'k': v}`;
//! * [`HostValue`] over a [`HostObject`] — an object of the host (a Python
//!   object the binding cannot turn into one of the above) that answers
//!   attribute, item, iteration and `str()` itself;
//! * [`py_str`] / [`py_repr`] — Python's `str()` and `repr()` of a value,
//!   floats included (`1e+16`, `inf`, `-0.0`);
//! * [`py_type_name`] — what Jinja2 names a type in its messages.

use std::fmt;
use std::sync::Arc;

use indexmap::IndexMap;
use minijinja::value::{Enumerator, Object, ObjectRepr, Tuple, ValueKind};
use minijinja::{Error, ErrorKind, State, Value};

/// A Python dict: keys in insertion order.
#[derive(Debug, Default, Clone)]
pub struct OrderedMap {
    entries: IndexMap<Value, Value>,
}

impl OrderedMap {
    /// An empty dict.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts `key` (moved to the end only when new, as a dict does).
    pub fn insert(&mut self, key: impl Into<Value>, value: impl Into<Value>) {
        self.entries.insert(key.into(), value.into());
    }

    /// Whether `key` is present.
    pub fn contains_key(&self, key: &str) -> bool {
        self.entries.contains_key(&Value::from(key))
    }

    /// The value under `key`.
    pub fn get(&self, key: &Value) -> Option<&Value> {
        self.entries.get(key)
    }

    /// The entries in insertion order.
    pub fn iter(&self) -> impl Iterator<Item = (&Value, &Value)> {
        self.entries.iter()
    }

    /// How many entries.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Whether the dict is empty.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The dict as a template value.
    pub fn into_value(self) -> Value {
        Value::from_object(self)
    }
}

impl<K: Into<Value>, V: Into<Value>> FromIterator<(K, V)> for OrderedMap {
    fn from_iter<I: IntoIterator<Item = (K, V)>>(iter: I) -> Self {
        let mut map = OrderedMap::new();
        for (key, value) in iter {
            map.insert(key, value);
        }
        map
    }
}

impl Object for OrderedMap {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Map
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        self.entries.get(key).cloned()
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        Enumerator::Values(self.entries.keys().cloned().collect())
    }

    fn enumerator_len(self: &Arc<Self>) -> Option<usize> {
        Some(self.entries.len())
    }

    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        method: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        let pairs = self.entries.iter().map(|(k, v)| (k.clone(), v.clone()));
        dict_method(pairs, |key| self.entries.get(key).cloned(), method, args)
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&dict_repr(self.entries.iter()))
    }
}

/// `items()`, `keys()`, `values()` and `get()` of a dict whose entries are
/// `pairs`; any other method is unknown.
pub(crate) fn dict_method(
    pairs: impl Iterator<Item = (Value, Value)>,
    lookup: impl Fn(&Value) -> Option<Value>,
    method: &str,
    args: &[Value],
) -> Result<Value, Error> {
    match method {
        "items" => {
            no_args(method, args)?;
            Ok(Value::from(
                pairs
                    .map(|(k, v)| Value::from_object(Tuple::new(vec![k, v])))
                    .collect::<Vec<_>>(),
            ))
        }
        "keys" => {
            no_args(method, args)?;
            Ok(Value::from(pairs.map(|(k, _)| k).collect::<Vec<_>>()))
        }
        "values" => {
            no_args(method, args)?;
            Ok(Value::from(pairs.map(|(_, v)| v).collect::<Vec<_>>()))
        }
        "get" => match args {
            [key] => Ok(lookup(key).unwrap_or(Value::from(()))),
            [key, default] => Ok(lookup(key).unwrap_or_else(|| default.clone())),
            [] => Err(type_error(format!(
                "get expected at least 1 argument, got {}",
                args.len()
            ))),
            _ => Err(type_error(format!(
                "get expected at most 2 arguments, got {}",
                args.len()
            ))),
        },
        _ => Err(Error::from(ErrorKind::UnknownMethod)),
    }
}

fn no_args(method: &str, args: &[Value]) -> Result<(), Error> {
    if args.is_empty() {
        Ok(())
    } else {
        Err(type_error(format!(
            "dict.{method}() takes no arguments ({} given)",
            args.len()
        )))
    }
}

/// A Python `TypeError` raised from inside a render; the reference lets it
/// escape unwrapped.
pub(crate) fn type_error(message: String) -> Error {
    Error::new(
        ErrorKind::InvalidOperation,
        format!("{TYPE_ERROR_TAG}{message}"),
    )
}

/// Detail of the error for an undefined value a filter or a method was
/// given; the provider names the value from the template source.
pub(crate) const UNDEFINED_OPERAND: &str = "\u{1}UndefinedOperand";

/// Marks an error detail as a Python `TypeError` of the reference.
pub(crate) const TYPE_ERROR_TAG: &str = "\u{1}TypeError:";

/// An object of the host the context holds as it is: the binding wraps a
/// Python object it does not convert, and every operation of a template on it
/// is answered by the object itself, under the reference's sandbox rules.
pub trait HostObject: fmt::Debug + Send + Sync {
    /// Python's `str(obj)`.
    fn py_str(&self) -> Result<String, Error>;
    /// Python's `repr(obj)`.
    fn py_repr(&self) -> Result<String, Error>;
    /// What Jinja2 names the type in a message (`"Foo object"`,
    /// `"mod.Foo object"`).
    fn type_name(&self) -> String;
    /// `obj.name` the way the sandbox resolves it: attribute, then item;
    /// `Err` carries a sandbox violation.
    fn attr(&self, name: &str) -> Result<Option<Value>, Error>;
    /// `obj[key]`: item, then attribute for a string key.
    fn item(&self, key: &Value) -> Result<Option<Value>, Error>;
    /// The values iterating over the object gives, `None` when it is not
    /// iterable.
    fn iterate(&self) -> Result<Option<Vec<Value>>, Error>;
    /// `bool(obj)`.
    fn truthy(&self) -> bool;
    /// `obj(*args)`.
    fn call(&self, args: &[Value]) -> Result<Value, Error>;
    /// `obj.method(*args)`.
    fn call_method(&self, method: &str, args: &[Value]) -> Result<Value, Error>;
    /// Whether the object is a mapping (iteration gives keys).
    fn is_mapping(&self) -> bool;
    /// Whether the object can be iterated over (a mapping included).
    fn is_iterable(&self) -> bool;
    /// The object itself, for the host to recognise its own objects when a
    /// template hands them back (as an argument of a call).
    fn as_any(&self) -> &dyn std::any::Any;
}

/// A [`HostObject`] as a template value.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct HostValue(pub Arc<dyn HostObject>);

impl HostValue {
    /// The host object as a template value.
    pub fn value(object: Arc<dyn HostObject>) -> Value {
        Value::from_object(HostValue(object))
    }
}

impl Object for HostValue {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        if self.0.is_mapping() {
            ObjectRepr::Map
        } else if self.0.is_iterable() {
            ObjectRepr::Iterable
        } else {
            ObjectRepr::Plain
        }
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        let found = match key.as_str() {
            Some(name) => self.0.attr(name),
            None => self.0.item(key),
        };
        match found {
            Ok(found) => found,
            Err(err) => Some(Invalid::carry(err)),
        }
    }

    fn enumerate(self: &Arc<Self>) -> Enumerator {
        match self.0.iterate() {
            Ok(Some(values)) => Enumerator::Values(values),
            Ok(None) | Err(_) => Enumerator::NonEnumerable,
        }
    }

    fn is_true(self: &Arc<Self>) -> bool {
        self.0.truthy()
    }

    fn call(self: &Arc<Self>, _state: &mut State<'_, '_>, args: &[Value]) -> Result<Value, Error> {
        self.0.call(args)
    }

    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        method: &str,
        args: &[Value],
    ) -> Result<Value, Error> {
        self.0.call_method(method, args)
    }

    fn render(self: &Arc<Self>, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self.0.py_str() {
            Ok(text) => f.write_str(&text),
            Err(_) => Err(fmt::Error),
        }
    }
}

/// A sandbox violation found while resolving an attribute, kept until the
/// value is used: Jinja2 hands back an undefined that raises
/// `SecurityError` on use, so merely testing `is defined` is allowed.
#[derive(Debug)]
pub(crate) struct Invalid {
    pub(crate) message: String,
}

impl Invalid {
    /// Whether `value` is an attribute the sandbox refused.
    pub fn is(value: &Value) -> bool {
        value.downcast_object_ref::<Invalid>().is_some()
    }

    fn carry(err: Error) -> Value {
        let detail = err.detail().unwrap_or_default();
        let message = detail
            .strip_prefix(crate::prompts::env::SECURITY_TAG)
            .unwrap_or(detail)
            .to_string();
        Value::from_object(Invalid { message })
    }
}

impl Invalid {
    fn security(&self) -> Error {
        Error::new(
            ErrorKind::UndefinedError,
            format!("{}{}", crate::prompts::env::SECURITY_TAG, self.message),
        )
    }
}

impl Object for Invalid {
    fn repr(self: &Arc<Self>) -> ObjectRepr {
        ObjectRepr::Plain
    }

    fn get_value(self: &Arc<Self>, key: &Value) -> Option<Value> {
        // The sandbox's getattr finds a dunder of the undefined itself,
        // refuses it and hands back an undefined for that refusal.
        let name = key.as_str()?;
        STRICT_UNDEFINED_ATTRIBUTES.contains(&name).then(|| {
            Value::from_object(Invalid {
                message: format!(
                    "access to attribute {} of 'StrictUndefined' object is unsafe.",
                    str_repr(name)
                ),
            })
        })
    }

    fn call(self: &Arc<Self>, _state: &mut State<'_, '_>, _args: &[Value]) -> Result<Value, Error> {
        Err(self.security())
    }

    fn call_method(
        self: &Arc<Self>,
        _state: &mut State<'_, '_>,
        _method: &str,
        _args: &[Value],
    ) -> Result<Value, Error> {
        Err(self.security())
    }
}

/// The dunder names a `StrictUndefined` has: the sandbox's getattr finds
/// them on the undefined it hands back for an unsafe attribute, refuses them
/// in turn, and so hands back another one.
pub(crate) const STRICT_UNDEFINED_ATTRIBUTES: &[&str] = &[
    "__add__",
    "__aiter__",
    "__bool__",
    "__call__",
    "__class__",
    "__complex__",
    "__contains__",
    "__delattr__",
    "__dir__",
    "__div__",
    "__doc__",
    "__eq__",
    "__float__",
    "__floordiv__",
    "__format__",
    "__ge__",
    "__getattr__",
    "__getattribute__",
    "__getitem__",
    "__getstate__",
    "__gt__",
    "__hash__",
    "__init__",
    "__init_subclass__",
    "__int__",
    "__iter__",
    "__le__",
    "__len__",
    "__lt__",
    "__mod__",
    "__module__",
    "__mul__",
    "__ne__",
    "__neg__",
    "__new__",
    "__pos__",
    "__pow__",
    "__radd__",
    "__rdiv__",
    "__reduce__",
    "__reduce_ex__",
    "__repr__",
    "__rfloordiv__",
    "__rmod__",
    "__rmul__",
    "__rpow__",
    "__rsub__",
    "__rtruediv__",
    "__setattr__",
    "__sizeof__",
    "__slots__",
    "__str__",
    "__sub__",
    "__subclasshook__",
    "__truediv__",
    "_fail_with_undefined_error",
    "_undefined_exception",
    "_undefined_hint",
    "_undefined_message",
    "_undefined_name",
    "_undefined_obj",
];

/// Python's `str(value)`.
pub fn py_str(value: &Value) -> Result<String, Error> {
    if let Some(text) = value.as_str() {
        return Ok(text.to_string());
    }
    if let Some(host) = value.downcast_object_ref::<HostValue>() {
        return host.0.py_str();
    }
    py_repr(value)
}

/// Python's `pprint.pformat(value)` for a value that fits one line: the
/// repr with every dict's keys sorted.
pub fn py_pformat(value: &Value) -> Result<String, Error> {
    let mut out = String::new();
    write_repr_sorted(&mut out, value, true, 0)?;
    Ok(out)
}

/// Python's `repr(value)`.
pub fn py_repr(value: &Value) -> Result<String, Error> {
    let mut out = String::new();
    write_repr(&mut out, value)?;
    Ok(out)
}

fn write_repr(out: &mut String, value: &Value) -> Result<(), Error> {
    write_repr_sorted(out, value, false, 0)
}

fn write_repr_sorted(
    out: &mut String,
    value: &Value,
    sort_dicts: bool,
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
    crate::exec::stack::grow(|| write_repr_level(out, value, sort_dicts, depth))
}

/// One level of [`write_repr_sorted`].
fn write_repr_level(
    out: &mut String,
    value: &Value,
    sort_dicts: bool,
    depth: usize,
) -> Result<(), Error> {
    let write_items = |out: &mut String, items: &[Value]| -> Result<(), Error> {
        for (idx, item) in items.iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            write_repr_sorted(out, item, sort_dicts, depth + 1)?;
        }
        Ok(())
    };
    let write_dict = |out: &mut String, pairs: Vec<(&Value, &Value)>| -> Result<(), Error> {
        let mut pairs = pairs;
        if sort_dicts {
            pairs.sort_by(|a, b| a.0.cmp(b.0));
        }
        out.push('{');
        for (idx, (key, item)) in pairs.into_iter().enumerate() {
            if idx > 0 {
                out.push_str(", ");
            }
            write_repr_sorted(out, key, sort_dicts, depth + 1)?;
            out.push_str(": ");
            write_repr_sorted(out, item, sort_dicts, depth + 1)?;
        }
        out.push('}');
        Ok(())
    };
    match value.kind() {
        ValueKind::Undefined => {
            return Err(Error::new(ErrorKind::UndefinedError, UNDEFINED_OPERAND));
        }
        ValueKind::None => out.push_str("None"),
        ValueKind::Bool => out.push_str(if value.is_true() { "True" } else { "False" }),
        ValueKind::Number => out.push_str(&number_str(value)),
        ValueKind::String => {
            let text = value.as_str().unwrap_or_default();
            out.push_str(&str_repr(text));
        }
        ValueKind::Bytes => {
            out.push_str(&bytes_repr(value.as_bytes().unwrap_or_default()));
        }
        _ => {
            if let Some(host) = value.downcast_object_ref::<HostValue>() {
                out.push_str(&host.0.py_repr()?);
            } else if let Some(map) = value.downcast_object_ref::<OrderedMap>() {
                write_dict(out, map.entries.iter().collect())?;
            } else if value.is_tuple() {
                let items: Vec<Value> = value.try_iter()?.collect();
                out.push('(');
                write_items(out, &items)?;
                if items.len() == 1 {
                    out.push(',');
                }
                out.push(')');
            } else if value.kind() == ValueKind::Map {
                let mut pairs = Vec::new();
                for key in value.try_iter()? {
                    let item = value.get_item(&key)?;
                    pairs.push((key, item));
                }
                write_dict(out, pairs.iter().map(|(k, v)| (k, v)).collect())?;
            } else if matches!(value.kind(), ValueKind::Seq | ValueKind::Iterable) {
                let items: Vec<Value> = value.try_iter()?.collect();
                out.push('[');
                write_items(out, &items)?;
                out.push(']');
            } else {
                out.push_str(&value.to_string());
            }
        }
    }
    Ok(())
}

fn dict_repr<'a>(pairs: impl Iterator<Item = (&'a Value, &'a Value)>) -> String {
    let map: OrderedMap = pairs.map(|(k, v)| (k.clone(), v.clone())).collect();
    py_repr(&map.into_value()).unwrap_or_else(|_| "{...}".to_string())
}

/// `str()` of a number value: an integer in decimal, a float as Python's
/// `repr(float)`.
fn number_str(value: &Value) -> String {
    if value.is_integer() {
        return value.to_string();
    }
    match f64::try_from(value.clone()) {
        Ok(float) => float_repr(float),
        Err(_) => value.to_string(),
    }
}

/// Python's `repr(float)`: the shortest digits that round-trip, positional
/// for decimal exponents in `-4..16`, scientific (`1e+16`, `1.5e-05`)
/// outside, always with a fractional part or an exponent.
pub fn float_repr(value: f64) -> String {
    if value.is_nan() {
        return "nan".to_string();
    }
    if value.is_infinite() {
        return if value > 0.0 { "inf" } else { "-inf" }.to_string();
    }
    if value == 0.0 {
        return if value.is_sign_negative() {
            "-0.0"
        } else {
            "0.0"
        }
        .to_string();
    }
    // `{:e}` gives the shortest round-trip digits as `d.ddde<exp>`.
    let sci = format!("{value:e}");
    let (mantissa, exponent) = sci.split_once('e').unwrap_or((&sci, "0"));
    let exponent: i32 = exponent.parse().unwrap_or(0);
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    const POSITIONAL_LOW: i32 = -4;
    const POSITIONAL_HIGH: i32 = 16;
    if (POSITIONAL_LOW..POSITIONAL_HIGH).contains(&exponent) {
        let point = exponent + 1;
        let body = if point <= 0 {
            format!("0.{}{}", "0".repeat((-point) as usize), digits)
        } else if point as usize >= digits.len() {
            format!("{}{}.0", digits, "0".repeat(point as usize - digits.len()))
        } else {
            let (int, frac) = digits.split_at(point as usize);
            format!("{int}.{frac}")
        };
        format!("{sign}{body}")
    } else {
        let (first, rest) = digits.split_at(1);
        let mantissa = if rest.is_empty() {
            first.to_string()
        } else {
            format!("{first}.{rest}")
        };
        let exp_sign = if exponent < 0 { '-' } else { '+' };
        format!("{sign}{mantissa}e{exp_sign}{:02}", exponent.abs())
    }
}

/// Python's `repr(str)`.
pub fn str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::with_capacity(text.len() + 2);
    out.push(quote);
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\t' => out.push_str("\\t"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if is_printable(c) => out.push(c),
            c => {
                let code = c as u32;
                if code < 0x100 {
                    out.push_str(&format!("\\x{code:02x}"));
                } else if code < 0x10000 {
                    out.push_str(&format!("\\u{code:04x}"));
                } else {
                    out.push_str(&format!("\\U{code:08x}"));
                }
            }
        }
    }
    out.push(quote);
    out
}

/// Python's `str.isprintable()` of one character: not in the Unicode
/// categories Other (Cc, Cf, Cs, Co, Cn) or Separator (Zl, Zp, Zs), the ASCII
/// space excepted. Rust's debug escaping uses the same categories; a leading
/// character keeps it from escaping a combining mark that starts the string.
fn is_printable(c: char) -> bool {
    if c == ' ' {
        return true;
    }
    if c.is_ascii() {
        return !c.is_ascii_control();
    }
    let probe: String = ['a', c].iter().collect();
    let escaped: String = probe.escape_debug().collect();
    escaped == probe
}

fn bytes_repr(bytes: &[u8]) -> String {
    let quote = if bytes.contains(&b'\'') && !bytes.contains(&b'"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::from("b");
    out.push(quote);
    for &b in bytes {
        match b {
            b'\\' => out.push_str("\\\\"),
            b'\t' => out.push_str("\\t"),
            b'\n' => out.push_str("\\n"),
            b'\r' => out.push_str("\\r"),
            b if b as char == quote => {
                out.push('\\');
                out.push(b as char);
            }
            0x20..=0x7e => out.push(b as char),
            b => out.push_str(&format!("\\x{b:02x}")),
        }
    }
    out.push(quote);
    out
}

/// What Jinja2's `object_type_repr` names the type of `value`: `None`, or
/// `"<type> object"`.
pub fn py_type_name(value: &Value) -> String {
    match value.kind() {
        ValueKind::None => "None".to_string(),
        ValueKind::Undefined => "Undefined object".to_string(),
        ValueKind::Bool => "bool object".to_string(),
        ValueKind::Number if value.is_integer() => "int object".to_string(),
        ValueKind::Number => "float object".to_string(),
        ValueKind::String => "str object".to_string(),
        ValueKind::Bytes => "bytes object".to_string(),
        _ => {
            if let Some(host) = value.downcast_object_ref::<HostValue>() {
                host.0.type_name()
            } else if value.is_tuple() {
                "tuple object".to_string()
            } else if value.kind() == ValueKind::Map {
                "dict object".to_string()
            } else if value.kind() == ValueKind::Seq {
                "list object".to_string()
            } else {
                "object".to_string()
            }
        }
    }
}

/// The bare Python type name of `value` (`str`, `dict`, ...), as the sandbox
/// names it in a `SecurityError`.
pub fn py_class_name(value: &Value) -> String {
    let full = py_type_name(value);
    match full.strip_suffix(" object") {
        Some(name) => name.rsplit('.').next().unwrap_or(name).to_string(),
        None => "NoneType".to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floats_render_as_python_repr() {
        for (value, want) in [
            (1.0, "1.0"),
            (1.5, "1.5"),
            (0.1, "0.1"),
            (1e16, "1e+16"),
            (1e15, "1000000000000000.0"),
            (123456789012345.6, "123456789012345.6"),
            (0.0001, "0.0001"),
            (0.00001, "1e-05"),
            (1.5e-7, "1.5e-07"),
            (-2.5e100, "-2.5e+100"),
            (-0.0, "-0.0"),
            (f64::INFINITY, "inf"),
            (f64::NEG_INFINITY, "-inf"),
            (f64::NAN, "nan"),
            (1.0 / 3.0, "0.3333333333333333"),
            (2.0f64.powi(60), "1.152921504606847e+18"),
        ] {
            assert_eq!(float_repr(value), want, "{value}");
        }
    }

    #[test]
    fn strings_repr_as_python() {
        assert_eq!(str_repr("a"), "'a'");
        assert_eq!(str_repr("it's"), "\"it's\"");
        assert_eq!(str_repr("it's \"x\""), "'it\\'s \"x\"'");
        assert_eq!(str_repr("a\nb\t\\"), "'a\\nb\\t\\\\'");
        assert_eq!(str_repr("\u{7}\u{7f}\u{a0}"), "'\\x07\\x7f\\xa0'");
        assert_eq!(str_repr("привет é\u{301}"), "'привет é\u{301}'");
        assert_eq!(str_repr("\u{200b}\u{2028}"), "'\\u200b\\u2028'");
        assert_eq!(str_repr("\u{1F600}"), "'\u{1F600}'");
        assert_eq!(str_repr("\u{e000}"), "'\\ue000'");
    }

    #[test]
    fn containers_repr_as_python() {
        let mut map = OrderedMap::new();
        map.insert("b", 1);
        map.insert("a", Value::from(vec![Value::from(true), Value::from(())]));
        map.insert("t", Value::from_object(Tuple::new(vec![Value::from("x")])));
        assert_eq!(
            py_str(&map.into_value()).unwrap(),
            "{'b': 1, 'a': [True, None], 't': ('x',)}"
        );
    }
}
