// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Python's `str()` and `repr()` of a JSON value, for the one place the
//! chain renders a payload value as text (`str(intent["tool_name"])`).
//!
//! Scalars are rendered exactly. A container is rendered as Python's
//! `repr` of the `dict`/`list` `json.loads` gives; a string inside one is
//! quoted and escaped as `repr` does for ASCII text, and non-ASCII text in
//! a container is refused (whether Python escapes a character there
//! depends on the Unicode database's notion of printable, which the crate
//! does not carry).

use serde_json::{Number, Value};

/// Decimal exponents at or above this print in scientific notation
/// (Python's `float_repr_style = 'short'`).
const FLOAT_REPR_EXP_HIGH: i32 = 16;
/// Decimal exponents below this print in scientific notation.
const FLOAT_REPR_EXP_LOW: i32 = -4;
/// The least number of exponent digits Python prints.
const FLOAT_REPR_EXP_DIGITS: usize = 2;
/// The first byte above ASCII.
const ASCII_END: u32 = 0x80;
/// ASCII DEL, escaped by `repr`.
const ASCII_DEL: char = '\u{7f}';
/// The first printable ASCII byte.
const ASCII_PRINTABLE_START: char = ' ';

/// Why a value could not be rendered.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct Unrenderable(pub(super) String);

/// `str(value)`.
pub(super) fn py_str(value: &Value) -> Result<String, Unrenderable> {
    match value {
        Value::String(text) => Ok(text.clone()),
        other => py_repr(other),
    }
}

/// `repr(value)`.
pub(super) fn py_repr(value: &Value) -> Result<String, Unrenderable> {
    let mut out = String::new();
    write_repr(value, &mut out)?;
    Ok(out)
}

fn write_repr(value: &Value, out: &mut String) -> Result<(), Unrenderable> {
    crate::exec::stack::deep(|| {
        match value {
            Value::Null => out.push_str("None"),
            Value::Bool(true) => out.push_str("True"),
            Value::Bool(false) => out.push_str("False"),
            Value::Number(number) => out.push_str(&number_repr(number)),
            Value::String(text) => out.push_str(&string_repr(text)?),
            Value::Array(items) => {
                out.push('[');
                for (index, item) in items.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    write_repr(item, out)?;
                }
                out.push(']');
            }
            Value::Object(entries) => {
                out.push('{');
                for (index, (key, item)) in entries.iter().enumerate() {
                    if index > 0 {
                        out.push_str(", ");
                    }
                    out.push_str(&string_repr(key)?);
                    out.push_str(": ");
                    write_repr(item, out)?;
                }
                out.push('}');
            }
        }
        Ok(())
    })
}

/// `repr(number)` of the `int` or `float` `json.loads` gives.
pub(super) fn number_repr(number: &Number) -> String {
    if let Some(value) = number.as_i64() {
        return value.to_string();
    }
    if let Some(value) = number.as_u64() {
        return value.to_string();
    }
    float_repr(number.as_f64().unwrap_or_default())
}

/// `repr(value)` of a finite `float`: the shortest digits that read back
/// to it, fixed between 1e-4 and 1e16, scientific outside.
pub(super) fn float_repr(value: f64) -> String {
    let scientific = format!("{value:e}");
    let (mantissa, exponent) = scientific
        .split_once('e')
        .expect("LowerExp of a finite f64 has an exponent");
    let exponent: i32 = exponent.parse().expect("an integer exponent");
    let (sign, mantissa) = match mantissa.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", mantissa),
    };
    let digits: String = mantissa.chars().filter(|c| *c != '.').collect();
    let mut out = String::from(sign);
    if (FLOAT_REPR_EXP_LOW..FLOAT_REPR_EXP_HIGH).contains(&exponent) {
        if exponent >= 0 {
            let whole = usize::try_from(exponent).expect("a non-negative exponent") + 1;
            if digits.len() <= whole {
                out.push_str(&digits);
                out.push_str(&"0".repeat(whole - digits.len()));
                out.push_str(".0");
            } else {
                out.push_str(&digits[..whole]);
                out.push('.');
                out.push_str(&digits[whole..]);
            }
        } else {
            let zeros = usize::try_from(-exponent).expect("a positive exponent") - 1;
            out.push_str("0.");
            out.push_str(&"0".repeat(zeros));
            out.push_str(&digits);
        }
    } else {
        out.push_str(&digits[..1]);
        if digits.len() > 1 {
            out.push('.');
            out.push_str(&digits[1..]);
        }
        out.push('e');
        out.push(if exponent < 0 { '-' } else { '+' });
        let magnitude = exponent.unsigned_abs().to_string();
        out.push_str(&"0".repeat(FLOAT_REPR_EXP_DIGITS.saturating_sub(magnitude.len())));
        out.push_str(&magnitude);
    }
    out
}

/// `repr(text)` for ASCII text; non-ASCII text is refused.
fn string_repr(text: &str) -> Result<String, Unrenderable> {
    if text.chars().any(|c| u32::from(c) >= ASCII_END) {
        return Err(Unrenderable(format!(
            "a container holding the non-ASCII text {text:?}"
        )));
    }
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
            c if c < ASCII_PRINTABLE_START || c == ASCII_DEL => {
                out.push_str(&format!("\\x{:02x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    Ok(out)
}

/// What the reference's `json.dumps(value, ensure_ascii=False,
/// separators=(",", ":"))` writes: keys in order, floats as Python's
/// `repr`, only `"`, `\\` and control characters escaped. Golden files
/// fix a payload by the SHA-256 of this text.
pub fn python_compact_json(value: &Value) -> String {
    let mut out = String::new();
    write_json(value, &mut out);
    out
}

fn write_json(value: &Value, out: &mut String) {
    crate::exec::stack::deep(|| match value {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(number) => out.push_str(&number_repr(number)),
        Value::String(text) => write_json_string(text, out),
        Value::Array(items) => {
            out.push('[');
            for (index, item) in items.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json(item, out);
            }
            out.push(']');
        }
        Value::Object(entries) => {
            out.push('{');
            for (index, (key, item)) in entries.iter().enumerate() {
                if index > 0 {
                    out.push(',');
                }
                write_json_string(key, out);
                out.push(':');
                write_json(item, out);
            }
            out.push('}');
        }
    })
}

fn write_json_string(text: &str, out: &mut String) {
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
            c if c < ASCII_PRINTABLE_START => {
                out.push_str(&format!("\\u{:04x}", u32::from(c)));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn floats_print_as_python_does() {
        for (value, text) in [
            (1.0, "1.0"),
            (0.1, "0.1"),
            (1e16, "1e+16"),
            (1.5e16, "1.5e+16"),
            (123_456.789, "123456.789"),
            (1e-4, "0.0001"),
            (1e-5, "1e-05"),
            (-2.5e-7, "-2.5e-07"),
            (-0.0, "-0.0"),
            (9_999_999_999_999_998.0, "9999999999999998.0"),
            (1e300, "1e+300"),
            (1_793_699_608.404_627_8, "1793699608.4046278"),
            (0.002_407_400_053_925_812_2, "0.0024074000539258122"),
        ] {
            assert_eq!(float_repr(value), text, "{value}");
        }
    }

    #[test]
    fn parsed_floats_print_back_as_written() {
        for text in [
            "1793699608.4046278",
            "0.0024074000539258122",
            "1e-07",
            "1e+16",
        ] {
            let value: Value = serde_json::from_str(text).unwrap();
            assert_eq!(python_compact_json(&value), text);
        }
    }

    #[test]
    fn compact_json_is_the_reference_dumps() {
        let value = json!({"b": [1, 1e16, -2.5e-7, null], "a": "q\"\\\n\u{1}é"});
        assert_eq!(
            python_compact_json(&value),
            "{\"b\":[1,1e+16,-2.5e-07,null],\"a\":\"q\\\"\\\\\\n\\u0001é\"}"
        );
    }

    #[test]
    fn containers_print_as_python_repr() {
        let value = json!({"a": [1, 2.0, null, true, "it's"], "b": {"c": "x\ny"}});
        assert_eq!(
            py_str(&value).unwrap(),
            "{'a': [1, 2.0, None, True, \"it's\"], 'b': {'c': 'x\\ny'}}"
        );
        assert_eq!(py_str(&json!("plain é")).unwrap(), "plain é");
        assert!(py_str(&json!(["é"])).is_err());
    }
}
