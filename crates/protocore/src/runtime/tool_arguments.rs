// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Reading one named value out of raw tool arguments.
//!
//! Translation of protocore/runtime/tool_arguments.py @ 5e0f073. The spellings
//! of a slot live on the host's [`ToolRoleMap`]; the path slot alone has a
//! canonical pair the runtime falls back to, because the runtime resolves a
//! path for its own state on every installation.

use serde_json::Value;

use crate::contracts::tool_roles::{ToolArgumentSlot, ToolRoleMap};

/// The two spellings a file target reaches the runtime under.
pub const PATH_ARG_KEYS: [&str; 2] = ["path", "file_path"];

/// Every spelling to try for `slot`, in priority order. A declared list
/// replaces the canonical pair; an empty result means the host declared
/// nothing and the slot has no floor.
pub fn argument_names(slot: ToolArgumentSlot, roles: &ToolRoleMap) -> Vec<String> {
    let declared = roles.aliases(slot);
    if !declared.is_empty() {
        return declared.to_vec();
    }
    if slot == ToolArgumentSlot::Path {
        return PATH_ARG_KEYS.iter().map(|k| (*k).to_string()).collect();
    }
    Vec::new()
}

fn first_string<'a>(
    arguments: &'a Value,
    slot: ToolArgumentSlot,
    roles: &ToolRoleMap,
    accept_empty: bool,
) -> Option<&'a str> {
    let object = arguments.as_object()?;
    argument_names(slot, roles).iter().find_map(|name| {
        object
            .get(name)
            .and_then(Value::as_str)
            .filter(|text| accept_empty || !text.is_empty())
    })
}

/// The first non-empty string `arguments` carries for `slot`, or `None`
/// (also when `arguments` is not an object).
pub fn string_argument<'a>(
    arguments: &'a Value,
    slot: ToolArgumentSlot,
    roles: &ToolRoleMap,
) -> Option<&'a str> {
    first_string(arguments, slot, roles, false)
}

/// As [`string_argument`], but an empty string counts as present: a
/// permission gate evaluates `{"command": ""}` as a command it saw.
pub fn present_string_argument<'a>(
    arguments: &'a Value,
    slot: ToolArgumentSlot,
    roles: &ToolRoleMap,
) -> Option<&'a str> {
    first_string(arguments, slot, roles, true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn declared(slot: ToolArgumentSlot, names: &[&str]) -> ToolRoleMap {
        ToolRoleMap::declare(
            Vec::<(String, Vec<crate::contracts::tool_roles::ToolRole>)>::new(),
            vec![(
                slot,
                names.iter().map(|n| n.to_string()).collect::<Vec<_>>(),
            )],
        )
    }

    #[test]
    fn the_path_slot_falls_back_to_the_canonical_pair() {
        let none = ToolRoleMap::default();
        assert_eq!(
            argument_names(ToolArgumentSlot::Path, &none),
            ["path", "file_path"]
        );
        assert!(argument_names(ToolArgumentSlot::ShellCommand, &none).is_empty());
        let args = json!({"path": "", "file_path": "/a"});
        assert_eq!(
            string_argument(&args, ToolArgumentSlot::Path, &none),
            Some("/a")
        );
        assert_eq!(
            present_string_argument(&args, ToolArgumentSlot::Path, &none),
            Some("")
        );
        assert_eq!(
            string_argument(&json!(["path"]), ToolArgumentSlot::Path, &none),
            None
        );
        assert_eq!(
            string_argument(&json!({"path": 3}), ToolArgumentSlot::Path, &none),
            None
        );
    }

    #[test]
    fn a_declaration_replaces_the_pair() {
        let roles = declared(ToolArgumentSlot::Path, &["file_path"]);
        assert_eq!(
            argument_names(ToolArgumentSlot::Path, &roles),
            ["file_path"]
        );
        assert_eq!(
            string_argument(&json!({"path": "/x"}), ToolArgumentSlot::Path, &roles),
            None
        );
    }
}
