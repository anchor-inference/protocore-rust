// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lean tool-surface names, schemas, and profile selection.

use indexmap::IndexMap;
use std::collections::{HashMap, HashSet};

use serde_json::{Value, json};

use crate::contracts::types::{ToolDefinition, ToolParameterSchema};

pub const TOOL_SURFACE_PROFILE_LEGACY: &str = "legacy";
pub const TOOL_SURFACE_PROFILE_LEAN: &str = "lean";
pub const TOOL_SURFACE_PROFILES: [&str; 2] =
    [TOOL_SURFACE_PROFILE_LEGACY, TOOL_SURFACE_PROFILE_LEAN];

pub const LEAN_TOOL_EXEC: &str = "exec";
pub const LEAN_TOOL_READ: &str = "read";
pub const LEAN_TOOL_READ_SILENT: &str = "read_silent";
pub const LEAN_TOOL_WRITE: &str = "write";
pub const LEAN_TOOL_FIND: &str = "find";
pub const LEAN_TOOL_SEARCH: &str = "search";
pub const LEAN_TOOL_ANSWER: &str = "answer";

pub const LEAN_TOOL_NAMES: [&str; 7] = [
    LEAN_TOOL_EXEC,
    LEAN_TOOL_READ,
    LEAN_TOOL_READ_SILENT,
    LEAN_TOOL_WRITE,
    LEAN_TOOL_FIND,
    LEAN_TOOL_SEARCH,
    LEAN_TOOL_ANSWER,
];

pub fn grounding_tracked_tools() -> HashSet<&'static str> {
    HashSet::from([LEAN_TOOL_READ])
}

fn schema(properties: IndexMap<String, Value>, required: Vec<String>) -> ToolParameterSchema {
    ToolParameterSchema {
        r#type: "object".into(),
        properties,
        required,
        additional_properties: None,
        chunkable_content_mutation: None,
    }
}

fn prop(type_name: &str, description: &str) -> Value {
    json!({"type": type_name, "description": description})
}

pub fn schemas() -> HashMap<&'static str, ToolParameterSchema> {
    let mut map = HashMap::new();
    map.insert(
        LEAN_TOOL_EXEC,
        schema(
            IndexMap::from([
                (
                    "path".into(),
                    prop(
                        "string",
                        "Path of the runtime binary to invoke (a binary the environment exposes via its runtime tool registry, e.g. a query or compute binary). Not a shell command line.",
                    ),
                ),
                (
                    "args".into(),
                    json!({
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Argument vector (argv) passed to the binary after its path. One element per argument; no shell quoting or word-splitting."
                    }),
                ),
                (
                    "stdin".into(),
                    prop(
                        "string",
                        "Optional standard-input body fed to the binary (e.g. a query string for a query binary). Empty string for binaries that take no stdin.",
                    ),
                ),
            ]),
            vec!["path".into()],
        ),
    );
    let read = schema(
        IndexMap::from([(
            "path".into(),
            prop("string", "Path of the file/record to read."),
        )]),
        vec!["path".into()],
    );
    map.insert(LEAN_TOOL_READ, read.clone());
    map.insert(LEAN_TOOL_READ_SILENT, read);
    map.insert(
        LEAN_TOOL_WRITE,
        schema(
            IndexMap::from([
                (
                    "path".into(),
                    prop("string", "Path of the file/record to create or modify."),
                ),
                ("content".into(), prop("string", "New content to write.")),
            ]),
            vec!["path".into(), "content".into()],
        ),
    );
    map.insert(
        LEAN_TOOL_FIND,
        schema(
            IndexMap::from([(
                "pattern".into(),
                prop("string", "Name/path glob or pattern to locate."),
            )]),
            vec!["pattern".into()],
        ),
    );
    map.insert(
        LEAN_TOOL_SEARCH,
        schema(
            IndexMap::from([(
                "query".into(),
                prop(
                    "string",
                    "Content query to search for across files/records.",
                ),
            )]),
            vec!["query".into()],
        ),
    );
    map.insert(
        LEAN_TOOL_ANSWER,
        schema(
            IndexMap::from([
                (
                    "message".into(),
                    prop("string", "The final answer text for the task."),
                ),
                (
                    "outcome".into(),
                    prop(
                        "string",
                        "Outcome / disposition code for the answer, drawn from the set the runtime's answer contract defines (the backend publishes its accepted values + their meaning). Set it to the value that matches how the task resolved.",
                    ),
                ),
                (
                    "refs".into(),
                    json!({
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "The minimal set of source paths whose content supports the answer."
                    }),
                ),
            ]),
            vec!["message".into()],
        ),
    );
    map
}

pub fn descriptions() -> HashMap<&'static str, &'static str> {
    HashMap::from([
        (
            LEAN_TOOL_EXEC,
            "Run a runtime binary by path with argv + optional stdin (e.g. a query/compute binary the environment provides via its runtime tool registry). This is NOT a shell — to read a file use the read tool; to list or locate files use find/search.",
        ),
        (
            LEAN_TOOL_READ,
            "Read a file/record and record its path as observed evidence. Use this for any source whose content may support your answer — recorded reads form your citation set.",
        ),
        (
            LEAN_TOOL_READ_SILENT,
            "Read a file/record WITHOUT recording it as evidence. Use this to browse or compare candidates you do not intend to cite, keeping your citation set minimal.",
        ),
        (
            LEAN_TOOL_WRITE,
            "Create or modify a file/record. Use only after reading the governing record/policy; confirm the result before reporting success.",
        ),
        (
            LEAN_TOOL_FIND,
            "Locate files/records by name or path pattern.",
        ),
        (LEAN_TOOL_SEARCH, "Search file/record contents by query."),
        (
            LEAN_TOOL_ANSWER,
            "Produce your final answer for the task. Set outcome to the disposition code your runtime's answer contract defines, and include in refs the minimal set of sources whose content supports your conclusion.",
        ),
    ])
}

pub fn is_lean_tool(name: &str) -> bool {
    LEAN_TOOL_NAMES.contains(&name)
}

pub fn lean_tool_definition(name: &str) -> Result<ToolDefinition, String> {
    let description = descriptions()
        .get(name)
        .copied()
        .ok_or_else(|| name.to_string())?;
    let parameters = schemas()
        .get(name)
        .cloned()
        .ok_or_else(|| name.to_string())?;
    Ok(ToolDefinition {
        name: name.to_string(),
        description: description.to_string(),
        parameters,
        preconditions: None,
        path_fields: None,
    })
}

pub fn lean_tool_surface() -> Vec<ToolDefinition> {
    LEAN_TOOL_NAMES
        .iter()
        .map(|n| lean_tool_definition(n).expect("canonical lean verb"))
        .collect()
}

pub fn select_tool_surface_profile(profile: &str, valid: &[&str]) -> String {
    if valid.contains(&profile) {
        profile.to_string()
    } else {
        TOOL_SURFACE_PROFILE_LEGACY.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pool_is_seven() {
        assert_eq!(LEAN_TOOL_NAMES.len(), 7);
        let surface = lean_tool_surface();
        assert_eq!(
            surface.iter().map(|d| d.name.as_str()).collect::<Vec<_>>(),
            LEAN_TOOL_NAMES
        );
        assert_eq!(surface[0].parameters.r#type, "object");
    }

    #[test]
    fn read_vs_silent() {
        let tracked = grounding_tracked_tools();
        assert!(tracked.contains(LEAN_TOOL_READ));
        assert!(!tracked.contains(LEAN_TOOL_READ_SILENT));
        let read = lean_tool_definition(LEAN_TOOL_READ).unwrap();
        let silent = lean_tool_definition(LEAN_TOOL_READ_SILENT).unwrap();
        assert_eq!(read.parameters.properties, silent.parameters.properties);
        assert_eq!(read.parameters.required, vec!["path"]);
        assert_ne!(read.description, silent.description);
    }

    #[test]
    fn profile_fallback() {
        assert_eq!(
            select_tool_surface_profile("lean", &TOOL_SURFACE_PROFILES),
            "lean"
        );
        assert_eq!(
            select_tool_surface_profile("nope", &TOOL_SURFACE_PROFILES),
            "legacy"
        );
    }
}
