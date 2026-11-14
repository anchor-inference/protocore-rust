// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Small Python behaviours the translation leans on: `str(x)` of a JSON
//! value, `text[:n]`, `json.loads` and `json.dumps(ensure_ascii=False)`.

use protocore::json_utils::{DumpOptions, dumps_serde, loads_lenient};
use serde_json::Value;

/// `text[:n]`: the first `n` characters.
pub fn head(text: &str, n: usize) -> &str {
    match text.char_indices().nth(n) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

/// `json.loads(text)`, `None` where Python raises `ValueError`.
pub fn json_loads(text: &str) -> Option<Value> {
    loads_lenient(text).ok()
}

/// `json.dumps(value, ensure_ascii=False)`.
pub fn json_dumps(value: &Value) -> String {
    dumps_serde(value, DumpOptions::default().utf8())
}

/// `repr(str)` of Python, for the strings inside a container's `str()`.
fn repr_str(text: &str) -> String {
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
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c if (c as u32) < 0x20 || c as u32 == 0x7f => {
                out.push_str(&format!("\\x{:02x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

/// `repr(x)` of a value parsed from JSON.
pub fn py_repr(value: &Value) -> String {
    protocore::exec::stack::deep(|| match value {
        Value::Null => "None".into(),
        Value::Bool(true) => "True".into(),
        Value::Bool(false) => "False".into(),
        Value::Number(_) => json_dumps(value),
        Value::String(text) => repr_str(text),
        Value::Array(items) => {
            let parts: Vec<String> = items.iter().map(py_repr).collect();
            format!("[{}]", parts.join(", "))
        }
        Value::Object(map) => {
            let parts: Vec<String> = map
                .iter()
                .map(|(key, item)| format!("{}: {}", repr_str(key), py_repr(item)))
                .collect();
            format!("{{{}}}", parts.join(", "))
        }
    })
}

/// `str(x)` of a value parsed from JSON.
pub fn py_str(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => py_repr(other),
    }
}

/// Python truthiness of a value parsed from JSON.
pub fn truthy(value: &Value) -> bool {
    match value {
        Value::Null => false,
        Value::Bool(flag) => *flag,
        Value::Number(number) => number.as_f64().is_none_or(|f| f != 0.0),
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(map) => !map.is_empty(),
    }
}

/// `value.get(key)` that is truthy, as in `a.get(k) or default`.
pub fn truthy_get<'a>(map: &'a serde_json::Map<String, Value>, key: &str) -> Option<&'a Value> {
    map.get(key).filter(|value| truthy(value))
}

/// `isinstance(x, int) and not isinstance(x, bool)`.
pub fn as_int(value: &Value) -> Option<i64> {
    match value {
        Value::Number(number) => number.as_i64().or_else(|| {
            number
                .as_u64()
                .map(|n| i64::try_from(n).unwrap_or(i64::MAX))
        }),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn head_cuts_characters() {
        assert_eq!(head("héllo", 2), "hé");
        assert_eq!(head("ab", 5), "ab");
    }

    #[test]
    fn str_of_containers_is_python_repr() {
        assert_eq!(
            py_str(&json!({"a": [1, null, true, "x'y"]})),
            "{'a': [1, None, True, \"x'y\"]}"
        );
        assert_eq!(py_str(&json!(1.5)), "1.5");
        assert_eq!(py_str(&json!("plain")), "plain");
    }
}
