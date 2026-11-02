// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Tool dependency graph with preconditions.
//!
//! A tool definition may declare `preconditions`: prerequisite patterns that
//! must already appear in the run's satisfied set before the tool may run. A
//! pattern is a bare tool name, `tool_name:{param}` with the parameter taken
//! from the current call's arguments, or `tool_name:prefix*` which matches any
//! recorded entry starting with the prefix.
//!
//! Nothing here calls a model, and every check is linear in the size of the
//! satisfied set.

use std::collections::HashSet;

use indexmap::IndexMap;
use regex::Regex;
use serde_json::Value;
use std::sync::LazyLock;

use crate::contracts::types::{ContentBlock, Message, MessageRole, ToolDefinition};

/// Helper-bag key for the satisfied-precondition set.
///
/// The set is stored as a sorted list so a snapshot stays JSON-friendly, and
/// read back as a set.
pub const SATISFIED_PRECONDITIONS_KEY: &str = "tool_preconditions.satisfied";

/// Matches a `{param_name}` placeholder in a precondition pattern.
pub const PARAM_PATTERN: &str = r"\{(\w+)\}";

static PARAM_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(PARAM_PATTERN).expect("placeholder pattern compiles"));

/// Argument names that carry a filesystem path and are normalised.
pub const DEFAULT_PATH_FIELDS: &[&str] = &[
    "path",
    "file_path",
    "source_path",
    "destination_path",
    "target_path",
];

/// Tool-name suffixes whose satisfaction is proved only by the destination.
///
/// A copy or a move may read from anywhere; only where it wrote proves an
/// artifact was persisted in the place a later precondition asks for.
pub const PATH_FIELDS_BY_TOOL_SUFFIX: &[(&str, &[&str])] = &[
    ("copy_path", &["destination_path"]),
    ("move_path", &["destination_path"]),
];

/// Collapse `.` and `..` the way a POSIX path is collapsed.
///
/// One or two leading slashes are kept as written and three or more collapse to
/// one, which is what the reference implementation's path module does.
fn normpath(path: &str) -> String {
    if path.is_empty() {
        return ".".to_string();
    }
    let mut initial_slashes = if path.starts_with('/') { 1 } else { 0 };
    if initial_slashes == 1 && path.starts_with("//") && !path.starts_with("///") {
        initial_slashes = 2;
    }
    let mut components: Vec<&str> = Vec::new();
    for component in path.split('/') {
        if component.is_empty() || component == "." {
            continue;
        }
        if component != ".."
            || (initial_slashes == 0 && components.is_empty())
            || components.last() == Some(&"..")
        {
            components.push(component);
        } else if !components.is_empty() {
            components.pop();
        }
    }
    let joined = components.join("/");
    let result = format!("{}{}", "/".repeat(initial_slashes), joined);
    if result.is_empty() {
        ".".to_string()
    } else {
        result
    }
}

/// Normalise a workspace-relative path so recording and checking agree.
///
/// An empty or `.` path keeps the caller's literal intent, so a root-level
/// check behaves the same however it was written.
pub fn normalize_path(value: &str) -> String {
    let normed = normpath(value);
    if normed == "." {
        let trimmed = value.trim_end_matches('/');
        if trimmed.is_empty() {
            return ".".to_string();
        }
        return trimmed.to_string();
    }
    normed
}

/// Render a value the way the reference implementation's `str` renders it.
///
/// A string is itself; everything else is rendered the way the reference
/// language prints it, which for a container means its own quoting rather than
/// the wire form's.
fn as_text(value: &Value) -> String {
    match value {
        Value::String(text) => text.clone(),
        other => as_repr(other),
    }
}

/// Render a value the way the reference implementation's `repr` renders it.
fn as_repr(value: &Value) -> String {
    match value {
        Value::Null => "None".to_string(),
        Value::Bool(true) => "True".to_string(),
        Value::Bool(false) => "False".to_string(),
        Value::Number(number) => number.to_string(),
        Value::String(text) => format!("'{}'", text.replace('\\', "\\\\").replace('\'', "\\'")),
        Value::Array(items) => {
            let rendered: Vec<String> = items.iter().map(as_repr).collect();
            format!("[{}]", rendered.join(", "))
        }
        Value::Object(map) => {
            let rendered: Vec<String> = map
                .iter()
                .map(|(key, value)| {
                    format!(
                        "{}: {}",
                        as_repr(&Value::String(key.clone())),
                        as_repr(value)
                    )
                })
                .collect();
            format!("{{{}}}", rendered.join(", "))
        }
    }
}

/// Substitute `{param}` placeholders in `pattern` from `arguments`.
///
/// A path-like value is normalised so a recorded entry and a later check use
/// the same spelling. A placeholder with no argument is left as written, so it
/// simply never matches.
pub fn resolve_precondition(pattern: &str, arguments: &IndexMap<String, Value>) -> String {
    let mut out = String::new();
    let mut last = 0usize;
    for capture in PARAM_RE.captures_iter(pattern) {
        let whole = capture.get(0).expect("whole match");
        let key = capture.get(1).expect("placeholder name").as_str();
        out.push_str(&pattern[last..whole.start()]);
        match arguments.get(key) {
            None | Some(Value::Null) => out.push_str(whole.as_str()),
            Some(value) => {
                let raw = as_text(value);
                if DEFAULT_PATH_FIELDS.contains(&key) {
                    out.push_str(&normalize_path(&raw));
                } else {
                    out.push_str(&raw);
                }
            }
        }
        last = whole.end();
    }
    out.push_str(&pattern[last..]);
    out
}

/// Check every precondition; return the reason for the first unmet one.
pub fn check_preconditions(
    preconditions: &[String],
    arguments: &IndexMap<String, Value>,
    satisfied: &HashSet<String>,
) -> Option<String> {
    for pattern in preconditions {
        let resolved = resolve_precondition(pattern, arguments);
        if !is_precondition_satisfied(&resolved, satisfied) {
            return Some(format!(
                "Precondition not met: '{resolved}' (from pattern '{pattern}'). \
Required tool must be called first."
            ));
        }
    }
    None
}

/// Whether a resolved precondition matches an earlier satisfaction.
pub fn is_precondition_satisfied(resolved: &str, satisfied: &HashSet<String>) -> bool {
    if satisfied.contains(resolved) {
        return true;
    }
    let Some(prefix) = resolved.strip_suffix('*') else {
        return false;
    };
    satisfied.iter().any(|entry| entry.starts_with(prefix))
}

/// The path fields whose values satisfy a later precondition for this tool.
pub fn satisfaction_path_fields(tool_name: &str, path_fields: Option<&[String]>) -> Vec<String> {
    let effective: Vec<String> = match path_fields {
        Some(fields) if !fields.is_empty() => fields.to_vec(),
        _ => DEFAULT_PATH_FIELDS.iter().map(|f| f.to_string()).collect(),
    };
    for (suffix, overridden) in PATH_FIELDS_BY_TOOL_SUFFIX {
        if tool_name.ends_with(suffix) {
            let kept: Vec<String> = overridden
                .iter()
                .filter(|field| effective.iter().any(|e| e == *field))
                .map(|field| field.to_string())
                .collect();
            if !kept.is_empty() {
                return kept;
            }
            return overridden.iter().map(|field| field.to_string()).collect();
        }
    }
    effective
}

/// Record that `tool_name` ran, satisfying later preconditions.
///
/// Both the bare tool name and one `tool_name:path` entry per path-like
/// argument are recorded, with the path normalised so a later check agrees.
pub fn record_satisfaction(
    tool_name: &str,
    arguments: &IndexMap<String, Value>,
    satisfied: &mut HashSet<String>,
    path_fields: Option<&[String]>,
) {
    satisfied.insert(tool_name.to_string());
    for field in satisfaction_path_fields(tool_name, path_fields) {
        if let Some(Value::String(value)) = arguments.get(&field) {
            if !value.is_empty() {
                satisfied.insert(format!("{tool_name}:{}", normalize_path(value)));
            }
        }
    }
}

/// Tool name to denial reason for every tool with an unmet bare precondition.
///
/// Only bare-name patterns are answerable here: a parameterised one needs the
/// arguments of a concrete call, so it stays enforced at dispatch.
pub fn compute_masked_tools(
    tool_definitions: &[ToolDefinition],
    satisfied: &HashSet<String>,
) -> IndexMap<String, String> {
    let mut masked = IndexMap::new();
    for tool in tool_definitions {
        let Some(preconditions) = tool.preconditions.as_ref() else {
            continue;
        };
        if preconditions.is_empty() {
            continue;
        }
        let bare: Vec<String> = preconditions
            .iter()
            .filter(|p| !p.contains('{'))
            .cloned()
            .collect();
        if bare.is_empty() {
            continue;
        }
        if let Some(denial) = check_preconditions(&bare, &IndexMap::new(), satisfied) {
            masked.insert(tool.name.clone(), denial);
        }
    }
    masked
}

/// Read a stored satisfied set out of whatever the helper bag holds.
///
/// A set, a list or a tuple all read the same way; every other shape reads as
/// nothing stored.
pub fn stored_satisfied_set(raw: Option<&Value>) -> HashSet<String> {
    let Some(Value::Array(entries)) = raw else {
        return HashSet::new();
    };
    entries
        .iter()
        .filter_map(|entry| match entry {
            Value::String(text) => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// Rebuild a satisfied set by replaying `(tool_name, arguments)` pairs.
pub fn rebuild_satisfied_set(history: &[(String, IndexMap<String, Value>)]) -> HashSet<String> {
    let mut rebuilt = HashSet::new();
    for (tool_name, arguments) in history {
        record_satisfaction(tool_name, arguments, &mut rebuilt, None);
    }
    rebuilt
}

/// The stored form of a satisfied set: sorted, so a snapshot is stable.
pub fn sorted_satisfied(satisfied: &HashSet<String>) -> Vec<String> {
    let mut entries: Vec<String> = satisfied.iter().cloned().collect();
    entries.sort();
    entries
}

/// Rebuild the satisfied set by replaying every tool use in a transcript.
///
/// Only an assistant message carries a tool use; a tool-role message carries
/// the result, which says nothing about where the call was made. Arguments come
/// out of the recorded JSON blob, and a blob that does not decode to an object
/// contributes no path.
pub fn derive_satisfied_from_messages(messages: &[Message]) -> HashSet<String> {
    let mut rebuilt = HashSet::new();
    for message in messages {
        if message.role != MessageRole::Assistant {
            continue;
        }
        for block in &message.content_blocks {
            let ContentBlock::ToolUse {
                name,
                arguments_json,
                ..
            } = block
            else {
                continue;
            };
            let mut arguments: IndexMap<String, Value> = IndexMap::new();
            if !arguments_json.is_empty() {
                if let Ok(Value::Object(map)) = serde_json::from_str::<Value>(arguments_json) {
                    arguments = map.into_iter().collect();
                }
            }
            record_satisfaction(name, &arguments, &mut rebuilt, None);
        }
    }
    rebuilt
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(pairs: &[(&str, Value)]) -> IndexMap<String, Value> {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.clone()))
            .collect()
    }

    fn set(entries: &[&str]) -> HashSet<String> {
        entries.iter().map(|e| e.to_string()).collect()
    }

    #[test]
    fn normpath_collapses_dot_segments() {
        assert_eq!(normalize_path("src/./big.py"), "src/big.py");
        assert_eq!(normalize_path("src//big.py"), "src/big.py");
        assert_eq!(normalize_path("src/deep/../big.py"), "src/big.py");
        assert_eq!(normalize_path("/workspace/big.py"), "/workspace/big.py");
        assert_eq!(normalize_path("//workspace"), "//workspace");
        assert_eq!(normalize_path("///workspace"), "/workspace");
        assert_eq!(normalize_path("src/big.py/"), "src/big.py");
    }

    #[test]
    fn empty_path_keeps_the_caller_intent() {
        assert_eq!(normalize_path(""), ".");
        assert_eq!(normalize_path("."), ".");
        assert_eq!(normalize_path("/"), "/");
    }

    #[test]
    fn placeholder_resolves_from_arguments() {
        let resolved = resolve_precondition(
            "AppendFile:{path}",
            &args(&[("path", Value::from("src/./big.py"))]),
        );
        assert_eq!(resolved, "AppendFile:src/big.py");
    }

    #[test]
    fn unresolved_placeholder_stays_literal() {
        let resolved = resolve_precondition("AppendFile:{path}", &IndexMap::new());
        assert_eq!(resolved, "AppendFile:{path}");
    }

    #[test]
    fn a_container_argument_prints_the_way_the_reference_prints_one() {
        let resolved = resolve_precondition(
            "Tool:{path}",
            &args(&[("path", serde_json::json!(["a", 1, true]))]),
        );
        assert_eq!(resolved, "Tool:['a', 1, True]");
        let mapped = resolve_precondition(
            "Tool:{mode}",
            &args(&[("mode", serde_json::json!({"k": "v"}))]),
        );
        assert_eq!(mapped, "Tool:{'k': 'v'}");
    }

    #[test]
    fn a_non_path_placeholder_is_not_normalised() {
        let resolved =
            resolve_precondition("Tool:{mode}", &args(&[("mode", Value::from("a/./b"))]));
        assert_eq!(resolved, "Tool:a/./b");
    }

    #[test]
    fn bare_precondition_is_checked_against_the_set() {
        assert!(
            check_preconditions(
                &["AppendFile".to_string()],
                &IndexMap::new(),
                &set(&["AppendFile"])
            )
            .is_none()
        );
        let reason = check_preconditions(
            &["AppendFile".to_string()],
            &IndexMap::new(),
            &HashSet::new(),
        )
        .expect("unmet precondition");
        assert!(reason.contains("AppendFile"));
        assert!(reason.contains("Required tool must be called first."));
    }

    #[test]
    fn prefix_precondition_matches_any_entry_below_it() {
        assert!(is_precondition_satisfied(
            "AppendFile:src/*",
            &set(&["AppendFile:src/deep/module.py"])
        ));
        assert!(!is_precondition_satisfied(
            "AppendFile:src/*",
            &set(&["AppendFile:tests/x.py"])
        ));
    }

    #[test]
    fn recording_adds_the_bare_name_and_each_path() {
        let mut satisfied = HashSet::new();
        record_satisfaction(
            "AppendFile",
            &args(&[("path", Value::from("src/big.py"))]),
            &mut satisfied,
            None,
        );
        assert!(satisfied.contains("AppendFile"));
        assert!(satisfied.contains("AppendFile:src/big.py"));
    }

    #[test]
    fn a_copy_records_only_where_it_wrote() {
        let mut satisfied = HashSet::new();
        record_satisfaction(
            "copy_path",
            &args(&[
                ("source_path", Value::from("src/a.py")),
                ("destination_path", Value::from("dst/a.py")),
            ]),
            &mut satisfied,
            None,
        );
        assert!(satisfied.contains("copy_path:dst/a.py"));
        assert!(!satisfied.contains("copy_path:src/a.py"));
    }

    #[test]
    fn declared_path_fields_replace_the_defaults() {
        let mut satisfied = HashSet::new();
        record_satisfaction(
            "Custom",
            &args(&[
                ("path", Value::from("x")),
                ("custom_path", Value::from("y")),
            ]),
            &mut satisfied,
            Some(&["custom_path".to_string()]),
        );
        assert!(satisfied.contains("Custom:y"));
        assert!(!satisfied.contains("Custom:x"));
    }

    #[test]
    fn a_non_string_argument_records_no_path() {
        let mut satisfied = HashSet::new();
        record_satisfaction(
            "Write",
            &args(&[("path", Value::from(3))]),
            &mut satisfied,
            None,
        );
        assert_eq!(satisfied, set(&["Write"]));
    }

    fn definition(name: &str, preconditions: &[&str]) -> ToolDefinition {
        ToolDefinition {
            name: name.to_string(),
            description: String::new(),
            parameters: crate::contracts::types::ToolParameterSchema {
                r#type: "object".to_string(),
                properties: IndexMap::new(),
                required: Vec::new(),
                additional_properties: None,
                chunkable_content_mutation: None,
            },
            preconditions: Some(preconditions.iter().map(|p| p.to_string()).collect()),
            path_fields: None,
        }
    }

    #[test]
    fn only_bare_preconditions_mask_a_tool() {
        let parameterised = definition("FinalizeFile", &["AppendFile:{path}"]);
        let bare = definition("Publish", &["Build"]);
        let masked = compute_masked_tools(&[parameterised, bare], &HashSet::new());
        assert!(!masked.contains_key("FinalizeFile"));
        assert!(masked.contains_key("Publish"));
    }

    #[test]
    fn a_stored_list_reads_back_as_a_set() {
        let raw = serde_json::json!(["A", "A:x", 3]);
        assert_eq!(stored_satisfied_set(Some(&raw)), set(&["A", "A:x"]));
        assert!(stored_satisfied_set(None).is_empty());
    }

    #[test]
    fn the_stored_form_is_sorted() {
        assert_eq!(
            sorted_satisfied(&set(&["b", "a", "c"])),
            vec!["a".to_string(), "b".to_string(), "c".to_string()]
        );
    }

    #[test]
    fn a_transcript_replays_into_the_same_entries() {
        let message = Message {
            role: MessageRole::Assistant,
            content_blocks: vec![ContentBlock::ToolUse {
                tool_call_id: "call-1".to_string(),
                name: "AppendFile".to_string(),
                arguments_json: r#"{"path": "src/big.py"}"#.to_string(),
            }],
            reasoning_content: None,
            created_at: crate::contracts::types::utc_now(),
            metadata: IndexMap::new(),
        };
        let rebuilt = derive_satisfied_from_messages(&[message]);
        assert_eq!(rebuilt, set(&["AppendFile", "AppendFile:src/big.py"]));
    }

    #[test]
    fn a_user_message_contributes_nothing() {
        let message = Message {
            role: MessageRole::User,
            content_blocks: vec![ContentBlock::ToolUse {
                tool_call_id: "call-1".to_string(),
                name: "AppendFile".to_string(),
                arguments_json: r#"{"path": "src/big.py"}"#.to_string(),
            }],
            reasoning_content: None,
            created_at: crate::contracts::types::utc_now(),
            metadata: IndexMap::new(),
        };
        assert!(derive_satisfied_from_messages(&[message]).is_empty());
    }
}
