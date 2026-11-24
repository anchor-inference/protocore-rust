// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/tool_preconditions.py @ 0e80b0c: the
//! per-tool dependency graph (`ToolDefinition.preconditions`).
//!
//! A precondition is `"tool_name"`, `"tool_name:{param}"` (the placeholder
//! filled from the call's arguments) or `"tool_name:prefix*"` (a prefix
//! match against a recorded satisfaction). The dispatcher checks a call's
//! preconditions before the permission gate and records the satisfactions
//! of every successful call on the run's state.

use std::collections::{BTreeMap, HashSet};

use serde_json::{Map, Value};

use crate::contracts::types::{ContentBlock, Message, MessageRole};
use crate::json_utils::loads_lenient;
use crate::runtime::result_eviction::posix_normpath;
use crate::runtime::text_analysis::pystr;

/// `_DEFAULT_PATH_FIELDS` (`tool_preconditions.py:48`).
pub const DEFAULT_PATH_FIELDS: [&str; 5] = [
    "path",
    "file_path",
    "source_path",
    "destination_path",
    "target_path",
];

/// `_PRECONDITION_PATH_FIELDS_BY_TOOL_SUFFIX` (`:56`), in its order.
pub const PATH_FIELDS_BY_TOOL_SUFFIX: [(&str, &[&str]); 2] = [
    ("copy_path", &["destination_path"]),
    ("move_path", &["destination_path"]),
];

/// The arguments of a call as the module reads them: `arguments.get(key)`
/// as `str(value)` (`None` for a missing key or a `None` value), and as a
/// `str` only when the value is one.
pub trait PreconditionArguments {
    /// `str(arguments.get(key))` unless the value is missing or `None`.
    fn text(&self, key: &str) -> Option<String>;
    /// `arguments.get(key)` when `isinstance(value, str)`.
    fn string(&self, key: &str) -> Option<String>;
}

impl PreconditionArguments for Map<String, Value> {
    fn text(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Value::Null => None,
            Value::String(s) => Some(s.clone()),
            Value::Bool(true) => Some("True".to_owned()),
            Value::Bool(false) => Some("False".to_owned()),
            Value::Number(n) => Some(python_number(n)),
            // `str()` of a list or dict is its `repr`, which JSON cannot
            // spell exactly (quotes); the native turn hands only JSON
            // arguments, and such a value never matches a recorded path.
            other => Some(crate::json_utils::marker::text(other)),
        }
    }

    fn string(&self, key: &str) -> Option<String> {
        match self.get(key)? {
            Value::String(s) => Some(s.clone()),
            _ => None,
        }
    }
}

fn python_number(n: &serde_json::Number) -> String {
    if let Some(f) = n.as_f64().filter(|_| n.is_f64()) {
        return crate::contracts::config::python_float_repr(f);
    }
    n.to_string()
}

/// `_normalize_path(value)` (`:62`): `posixpath.normpath`, except that an
/// empty or `.` result keeps the caller's text without trailing slashes.
pub fn normalize_path(value: &str) -> String {
    let normed = posix_normpath(value);
    if normed == "." {
        let stripped = value.trim_end_matches('/');
        return if stripped.is_empty() {
            ".".to_owned()
        } else {
            stripped.to_owned()
        };
    }
    normed
}

/// `resolve_precondition(pattern, arguments)` (`:77`): every `{name}`
/// (`_PARAM_RE = r"\{(\w+)\}"`) replaced by the argument's text, a path
/// field's normalised; a placeholder without a value stays as written.
pub fn resolve_precondition(pattern: &str, arguments: &dyn PreconditionArguments) -> String {
    let mut out = String::with_capacity(pattern.len());
    let mut rest = pattern;
    while let Some(open) = rest.find('{') {
        out.push_str(&rest[..open]);
        let after = &rest[open + 1..];
        let word_len: usize = after
            .chars()
            .take_while(|c| pystr::is_word(*c))
            .map(char::len_utf8)
            .sum();
        if word_len > 0 && after[word_len..].starts_with('}') {
            let key = &after[..word_len];
            match arguments.text(key) {
                Some(raw) if DEFAULT_PATH_FIELDS.contains(&key) => {
                    out.push_str(&normalize_path(&raw));
                }
                Some(raw) => out.push_str(&raw),
                None => {
                    out.push('{');
                    out.push_str(key);
                    out.push('}');
                }
            }
            rest = &after[word_len + 1..];
        } else {
            // Not a placeholder: the brace is text and the scan goes on
            // from the next character.
            out.push('{');
            rest = after;
        }
    }
    out.push_str(rest);
    out
}

/// `_is_precondition_satisfied(resolved=, satisfied=)` (`:124`).
pub fn is_precondition_satisfied(resolved: &str, satisfied: &HashSet<String>) -> bool {
    if satisfied.contains(resolved) {
        return true;
    }
    let Some(prefix) = resolved.strip_suffix('*') else {
        return false;
    };
    satisfied.iter().any(|entry| entry.starts_with(prefix))
}

/// `check_preconditions(preconditions=, arguments=, satisfied=)` (`:102`):
/// the denial of the first unmet precondition, or `None`.
pub fn check_preconditions<S: AsRef<str>>(
    preconditions: &[S],
    arguments: &dyn PreconditionArguments,
    satisfied: &HashSet<String>,
) -> Option<String> {
    for pattern in preconditions {
        let pattern = pattern.as_ref();
        let resolved = resolve_precondition(pattern, arguments);
        if !is_precondition_satisfied(&resolved, satisfied) {
            return Some(format!(
                "Precondition not met: '{resolved}' (from pattern '{pattern}'). Required tool \
                 must be called first."
            ));
        }
    }
    None
}

/// `_satisfaction_path_fields(tool_name=, path_fields=)` (`:134`): an empty
/// or absent list is the default fields.
pub fn satisfaction_path_fields(tool_name: &str, path_fields: Option<&[String]>) -> Vec<String> {
    let effective: Vec<String> = match path_fields {
        Some(fields) if !fields.is_empty() => fields.to_vec(),
        _ => DEFAULT_PATH_FIELDS
            .iter()
            .map(|f| (*f).to_owned())
            .collect(),
    };
    for (suffix, overridden) in PATH_FIELDS_BY_TOOL_SUFFIX {
        if tool_name.ends_with(suffix) {
            let kept: Vec<String> = overridden
                .iter()
                .filter(|field| effective.iter().any(|e| e == *field))
                .map(|field| (*field).to_owned())
                .collect();
            return if kept.is_empty() {
                overridden.iter().map(|f| (*f).to_owned()).collect()
            } else {
                kept
            };
        }
    }
    effective
}

/// `record_satisfaction(tool_name=, arguments=, satisfied=, path_fields=)`
/// (`:154`): the bare name, and `name:path` for every non-empty string path
/// argument, normalised.
pub fn record_satisfaction(
    tool_name: &str,
    arguments: &dyn PreconditionArguments,
    satisfied: &mut HashSet<String>,
    path_fields: Option<&[String]>,
) {
    satisfied.insert(tool_name.to_owned());
    for field in satisfaction_path_fields(tool_name, path_fields) {
        if let Some(value) = arguments.string(&field).filter(|v| !v.is_empty()) {
            satisfied.insert(format!("{tool_name}:{}", normalize_path(&value)));
        }
    }
}

/// No arguments at all (`arguments={}`).
struct NoArguments;

impl PreconditionArguments for NoArguments {
    fn text(&self, _key: &str) -> Option<String> {
        None
    }
    fn string(&self, _key: &str) -> Option<String> {
        None
    }
}

/// `compute_masked_tools(tool_definitions=, satisfied=)` (`:178`) over
/// `(name, preconditions)` pairs: the denial of every tool whose bare-name
/// preconditions (no `{`) are not met. A later tool of the same name
/// overwrites an earlier one's entry, as a `dict` assignment does; the
/// result keeps first-insertion order.
pub fn compute_masked_tools<'a, I>(tools: I, satisfied: &HashSet<String>) -> Vec<(String, String)>
where
    I: IntoIterator<Item = (&'a str, &'a [String])>,
{
    let mut masked: Vec<(String, String)> = Vec::new();
    let mut at: BTreeMap<String, usize> = BTreeMap::new();
    for (name, preconditions) in tools {
        if preconditions.is_empty() {
            continue;
        }
        let bare: Vec<&str> = preconditions
            .iter()
            .map(String::as_str)
            .filter(|p| !p.contains('{'))
            .collect();
        if bare.is_empty() {
            continue;
        }
        if let Some(denial) = check_preconditions(&bare, &NoArguments, satisfied) {
            match at.get(name) {
                Some(&i) => masked[i].1 = denial,
                None => {
                    at.insert(name.to_owned(), masked.len());
                    masked.push((name.to_owned(), denial));
                }
            }
        }
    }
    masked
}

/// `derive_satisfied_from_messages(messages)` (`:208`): the satisfied set
/// rebuilt from every `tool_use` of the assistant messages, arguments
/// decoded from `arguments_json` (an undecodable or non-object blob is no
/// arguments).
pub fn derive_satisfied_from_messages<'a, I>(messages: I) -> HashSet<String>
where
    I: IntoIterator<Item = &'a Message>,
{
    let mut rebuilt = HashSet::new();
    for message in messages {
        if message.role != MessageRole::Assistant {
            continue;
        }
        for block in &message.content_blocks {
            let ContentBlock::ToolUse(block) = block else {
                continue;
            };
            let arguments = decode_arguments(&block.arguments_json);
            record_satisfaction(&block.name, &arguments, &mut rebuilt, None);
        }
    }
    rebuilt
}

/// `json.loads(raw)` when it is a dict, else `{}` (`:244-252`).
pub fn decode_arguments(raw: &str) -> Map<String, Value> {
    if raw.is_empty() {
        return Map::new();
    }
    match loads_lenient(raw) {
        Ok(Value::Object(map)) => map,
        _ => Map::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn args(value: Value) -> Map<String, Value> {
        value.as_object().cloned().unwrap()
    }

    #[test]
    fn placeholders_resolve_and_paths_normalise() {
        let a = args(json!({"path": "./a//b/../c/", "n": 3, "x": null}));
        assert_eq!(resolve_precondition("Append:{path}", &a), "Append:a/c");
        assert_eq!(resolve_precondition("T:{n}:{x}:{y}", &a), "T:3:{x}:{y}");
        assert_eq!(resolve_precondition("T:{a b}{", &a), "T:{a b}{");
        assert_eq!(normalize_path("./"), ".");
        assert_eq!(normalize_path(""), ".");
        // `posixpath.normpath("x/..")` is `.`, so the text stays as written.
        assert_eq!(normalize_path("x/.."), "x/..");
    }

    #[test]
    fn a_prefix_pattern_matches_a_recorded_entry() {
        let mut satisfied = HashSet::new();
        record_satisfaction(
            "Append",
            &args(json!({"path": "out/a.md"})),
            &mut satisfied,
            None,
        );
        assert!(check_preconditions(&["Append:out/*"], &Map::new(), &satisfied).is_none());
        let denial =
            check_preconditions(&["Write:{path}"], &args(json!({"path": "q"})), &satisfied);
        assert_eq!(
            denial.as_deref(),
            Some(
                "Precondition not met: 'Write:q' (from pattern 'Write:{path}'). Required tool \
                 must be called first."
            )
        );
    }

    #[test]
    fn copy_records_only_the_destination() {
        let mut satisfied = HashSet::new();
        record_satisfaction(
            "fs_copy_path",
            &args(json!({"source_path": "a", "destination_path": "b"})),
            &mut satisfied,
            None,
        );
        assert!(satisfied.contains("fs_copy_path:b"));
        assert!(!satisfied.contains("fs_copy_path:a"));
    }

    #[test]
    fn masked_tools_keep_the_last_denial_of_a_name() {
        let pre = vec!["A".to_owned()];
        let param = vec!["A:{path}".to_owned()];
        let masked = compute_masked_tools(
            [
                ("F", pre.as_slice()),
                ("G", param.as_slice()),
                ("F", pre.as_slice()),
            ],
            &HashSet::new(),
        );
        assert_eq!(masked.len(), 1);
        assert_eq!(masked[0].0, "F");
    }
}
