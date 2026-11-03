// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/contracts/tool_chunking.py @ 5e0f073: which
//! tools are chunkable content-mutation tools.

use std::collections::BTreeSet;

use crate::contracts::tool_roles::{BYTE_PRODUCING_ROLES, ToolRoleMap};

/// The argument a chunkable tool carries its body in.
pub const CHUNKABLE_CONTENT_FIELD: &str = "content";
/// The schema key a tool declares itself chunkable with.
pub const CHUNKABLE_CONTENT_MUTATION_SCHEMA_KEY: &str = "x-protocore-chunkable-content-mutation";

/// The host's tools whose cut `content` body the chunk protocol can repair.
pub fn chunkable_content_mutation_names(roles: &ToolRoleMap) -> BTreeSet<String> {
    roles.names_with(&BYTE_PRODUCING_ROLES)
}

/// Whether a tool is a chunkable content-mutation tool: `content` is
/// required, and the tool opted in or produces bytes by role.
pub fn is_chunkable_content_mutation<'a>(
    tool_name: Option<&str>,
    required: impl IntoIterator<Item = &'a str>,
    chunkable_flag: Option<bool>,
    roles: &ToolRoleMap,
) -> bool {
    if !required
        .into_iter()
        .any(|field| field == CHUNKABLE_CONTENT_FIELD)
    {
        return false;
    }
    if chunkable_flag == Some(true) {
        return true;
    }
    tool_name.is_some_and(|name| {
        !name.is_empty() && chunkable_content_mutation_names(roles).contains(name)
    })
}
