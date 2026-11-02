// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Chunkable content-mutation classification.
pub const CHUNKABLE_CONTENT_FIELD: &str = "content";
pub const CHUNKABLE_CONTENT_MUTATION_SCHEMA_KEY: &str = "x-protocore-chunkable-content-mutation";
pub const CHUNKABLE_CONTENT_MUTATION_ALLOWLIST: &[&str] = &["Write", "AppendFile"];
pub fn is_chunkable_content_mutation(
    tool_name: Option<&str>,
    required: &[String],
    chunkable_flag: Option<bool>,
) -> bool {
    let has_content = required.iter().any(|f| f == CHUNKABLE_CONTENT_FIELD);
    if !has_content {
        return false;
    }
    if chunkable_flag == Some(true) {
        return true;
    }
    tool_name.is_some_and(|n| CHUNKABLE_CONTENT_MUTATION_ALLOWLIST.contains(&n))
}
