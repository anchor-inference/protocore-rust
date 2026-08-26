// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Lean tool-surface names and profile identifiers.
pub const TOOL_SURFACE_PROFILE_LEGACY: &str = "legacy";
pub const TOOL_SURFACE_PROFILE_LEAN: &str = "lean";
pub const LEAN_TOOL_EXEC: &str = "exec";
pub const LEAN_TOOL_READ: &str = "read";
pub const LEAN_TOOL_READ_SILENT: &str = "read_silent";
pub const LEAN_TOOL_WRITE: &str = "write";
pub const LEAN_TOOL_FIND: &str = "find";
pub const LEAN_TOOL_SEARCH: &str = "search";
pub const LEAN_TOOL_ANSWER: &str = "answer";
pub const LEAN_TOOL_NAMES: &[&str] = &[
    LEAN_TOOL_EXEC, LEAN_TOOL_READ, LEAN_TOOL_READ_SILENT, LEAN_TOOL_WRITE,
    LEAN_TOOL_FIND, LEAN_TOOL_SEARCH, LEAN_TOOL_ANSWER,
];
pub fn is_lean_tool(name: &str) -> bool { LEAN_TOOL_NAMES.contains(&name) }
