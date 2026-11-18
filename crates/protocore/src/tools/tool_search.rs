// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/tools/tool_search.py @ 5e0f073.
//!
//! The `ToolSearch` tool's contract: its name and query prefixes, the input
//! model ([`ToolSearchInput`]: a description, exact names, a group, or any of
//! them; a comma-separated `select` is a list of names), and the pure parts
//! of the tool: the header that tells loaded tools from tools already on the
//! surface, and the readings of the run's numbers.

use serde::{Deserialize, Serialize};
use serde_json::Value;

/// The name of the tool that searches the deferred tools.
pub const TOOL_SEARCH_TOOL_NAME: &str = "ToolSearch";
/// The query form that names tools exactly instead of describing them.
pub const SELECT_PREFIX: &str = "select:";
/// A `select` entry that names a whole group rather than one tool.
pub const GROUP_PREFIX: &str = "group:";
/// Used when the run carries no constants.
pub const DEFAULT_MAX_RESULTS: i64 = 8;
/// How many of the best matches it loads by default.
pub const DEFAULT_AUTOLOAD: i64 = 3;
/// How many near names an unknown `select` name is answered with.
pub const SUGGESTIONS: usize = 3;
/// How close a suggestion must be.
pub const SUGGESTION_CUTOFF: f64 = 0.5;
/// The longest `query`.
pub const QUERY_MAX_LENGTH: usize = 1000;
/// The longest `group`.
pub const GROUP_MAX_LENGTH: usize = 200;

/// `ToolSearchInput`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
#[non_exhaustive]
pub struct ToolSearchInput {
    /// What you need the tool to do, in a few words (e.g. 'start a background service'), or
    /// 'select:' followed by exact tool names separated by commas (e.g. 'select:Name1,Name2') to
    /// load those.
    #[serde(default)]
    pub query: String,
    /// Models reach for a separate key as often as for the prefix inside the query; refusing it
    /// only costs them a turn to learn the other spelling.
    #[serde(default)]
    pub select: Vec<String>,
    /// The exact name of a tool group from the list of available tools, to load every tool in it.
    #[serde(default)]
    pub group: String,
}

fn py_strip(text: &str) -> &str {
    text.trim_matches(crate::runtime::text_analysis::pystr::is_space)
}

/// Read a `ToolSearchInput`: a string `select` is split at commas into the
/// non-blank stripped names first (the reference's before-validator).
pub fn load_input(mut document: Value) -> Result<ToolSearchInput, String> {
    if let Some(object) = document.as_object_mut()
        && let Some(Value::String(text)) = object.get("select")
    {
        let names: Vec<Value> = text
            .split(',')
            .map(py_strip)
            .filter(|name| !name.is_empty())
            .map(|name| Value::String(name.to_owned()))
            .collect();
        object.insert("select".to_owned(), Value::Array(names));
    }
    serde_json::from_value(document).map_err(|e| e.to_string())
}

/// The field checks and `_something_asked` of `ToolSearchInput`.
pub fn check_input(input: &ToolSearchInput) -> Result<(), String> {
    if input.query.chars().count() > QUERY_MAX_LENGTH {
        return Err(format!(
            "query: String should have at most {QUERY_MAX_LENGTH} characters"
        ));
    }
    if input.group.chars().count() > GROUP_MAX_LENGTH {
        return Err(format!(
            "group: String should have at most {GROUP_MAX_LENGTH} characters"
        ));
    }
    if py_strip(&input.query).is_empty()
        && input.select.is_empty()
        && py_strip(&input.group).is_empty()
    {
        return Err(
            "Value error, pass a 'query' describing the tool, 'select' with exact names, \
                    or 'group' with a group's name"
                .to_owned(),
        );
    }
    Ok(())
}

/// `_loaded_header(loaded, advertised)`: what the call loaded, told apart
/// from what the model could call already.
pub fn loaded_header(loaded: &[String], advertised: Option<&[String]>) -> Vec<String> {
    let already: Vec<&str> = loaded
        .iter()
        .filter(|name| advertised.is_some_and(|names| names.contains(name)))
        .map(String::as_str)
        .collect();
    let fresh: Vec<&str> = loaded
        .iter()
        .map(String::as_str)
        .filter(|name| !already.contains(name))
        .collect();
    let mut lines = Vec::new();
    if !fresh.is_empty() {
        lines.push(format!(
            "Loaded, and callable from your next step: {}.",
            fresh.join(", ")
        ));
    }
    if !already.is_empty() {
        lines.push(format!(
            "Already in your tool list, nothing to load: {}.",
            already.join(", ")
        ));
    }
    if lines.is_empty() {
        lines.push("Nothing was loaded.".to_owned());
    }
    lines
}

/// `_positive(value, default)`: an integer above zero (not a bool), else `default`.
pub fn positive(value: &Value, default: i64) -> i64 {
    match value.as_i64() {
        Some(number) if number > 0 && !value.is_boolean() => number,
        _ => default,
    }
}

/// `_non_negative(value, default)`.
pub fn non_negative(value: &Value, default: i64) -> i64 {
    match value.as_i64() {
        Some(number) if number >= 0 && !value.is_boolean() => number,
        _ => default,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn a_comma_separated_select_is_a_list() {
        let input = load_input(json!({"select": " A, ,B "})).unwrap();
        assert_eq!(input.select, vec!["A", "B"]);
        assert!(check_input(&input).is_ok());
        let empty = load_input(json!({"query": "  "})).unwrap();
        assert!(check_input(&empty).is_err());
    }

    #[test]
    fn the_header_tells_fresh_from_already() {
        let loaded = vec!["A".to_owned(), "B".to_owned()];
        let advertised = vec!["B".to_owned()];
        assert_eq!(
            loaded_header(&loaded, Some(&advertised)),
            vec![
                "Loaded, and callable from your next step: A.",
                "Already in your tool list, nothing to load: B."
            ]
        );
        assert_eq!(loaded_header(&[], None), vec!["Nothing was loaded."]);
        assert_eq!(positive(&json!(true), 8), 8);
        assert_eq!(non_negative(&json!(0), 3), 0);
    }
}
