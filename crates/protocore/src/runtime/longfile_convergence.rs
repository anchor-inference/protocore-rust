// This Source Code Form is subject to the terms of the Mozilla Public
// License, v. 2.0. If a copy of the MPL was not distributed with this
// file, You can obtain one at https://mozilla.org/MPL/2.0/.

//! Translation of protocore/runtime/longfile_convergence.py @ 5e0f073.
//!
//! Runtime-driven, stall-aware large-file convergence: the pure decision
//! logic that drives a large-file write to completion on a weak model at a
//! small per-call output cap. A stall (no byte-adding mutation for
//! `longfile_stall_turns` turns) on a truncation-gated file forces the host's
//! append tool, a plateau or a stall on a file past its floor forces the
//! sealing tool, and a hard guard never seals an empty or below-floor file.
//! Every force is bounded by the `longfile_max_forced_*` budgets.
//!
//! The state the pin keeps on the engine as `_longfile_*` is
//! [`LongfileState`], the engine's slot of this module. The stall clock
//! (`_turns_since_last_byte_adding_mutation`, `_longfile_turn_added_bytes`)
//! is the engine state's, read by the turn's skeleton too; the functions
//! take it as a [`StallClock`] beside the slot, and the engine wrappers
//! read it before and write it back after (the two live under locks of
//! one level, which a thread may not hold together).

use std::collections::BTreeSet;

use indexmap::IndexMap;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::contracts::runtime_constants::LoopConstants;
use crate::contracts::tool_roles::{BYTE_PRODUCING_ROLES, ToolArgumentSlot, ToolRole, ToolRoleMap};
use crate::contracts::types::{ContentBlock, ToolCall};
use crate::ports::history::HistorySnapshot;
use crate::runtime::pending_reads::map_string_argument;
use crate::runtime::query_engine::QueryEngine;

/// Logger of the module.
pub const LOGGER: &str = "protocore.runtime.longfile_convergence";

/// `FORCE_NEXT_TOOL_ATTR` (`longfile_convergence.py:184`).
pub const FORCE_NEXT_TOOL_ATTR: &str = "_longfile_force_next_tool";
/// `_TURN_ADDED_BYTES_ATTR` (`:191`).
pub const TURN_ADDED_BYTES_ATTR: &str = "_longfile_turn_added_bytes";
/// `_ROLES_WARNED_ATTR` (`:108`).
pub const ROLES_WARNED_ATTR: &str = "_longfile_roles_warned";

/// The placeholder of the continue message when no file is bound
/// (`build_continue_message`, `:792`).
pub const UNBOUND_PATH_DISPLAY: &str = "the target file";

/// The two decisions the driver can reach (`ForcedRole`): roles, not names.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum ForcedRole {
    /// The tool appends to the file.
    AppendsPath,
    /// The tool finalises the file.
    FinalizesPath,
}

impl ForcedRole {
    /// The tool role the decision forces.
    pub fn role(self) -> ToolRole {
        match self {
            ForcedRole::AppendsPath => ToolRole::AppendsPath,
            ForcedRole::FinalizesPath => ToolRole::FinalizesPath,
        }
    }
}

/// The forced-tool hint (`_longfile_force_next_tool`). A host may set any
/// value there; only a string is a hint (`peek_force_next_tool`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub enum ForceHint {
    /// Unset or `None`.
    #[default]
    Unset,
    /// A tool name.
    Name(String),
    /// Something that is not a string (kept so a read says it is set).
    Other,
}

/// The engine's convergence state (`query_engine.py:1713-1784`, plus the
/// two transient attributes the module sets with `setattr`).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct LongfileState {
    /// `_longfile_forced_appends`.
    pub forced_appends: i64,
    /// `_longfile_forced_finalizes`.
    pub forced_finalizes: i64,
    /// `_longfile_active_path`.
    pub active_path: Option<String>,
    /// `_longfile_active_file_bytes`.
    pub active_file_bytes: i64,
    /// `_longfile_active_file_lines`.
    pub active_file_lines: i64,
    /// `_longfile_mutation_deltas`.
    pub mutation_deltas: Vec<i64>,
    /// `_longfile_last_mutation_truncated`.
    pub last_mutation_truncated: bool,
    /// `_longfile_finalized`.
    pub finalized: bool,
    /// `_longfile_truncated_paths` (a set).
    pub truncated_paths: BTreeSet<String>,
    /// `_longfile_appends_per_path` (a dict: insertion order).
    pub appends_per_path: IndexMap<String, i64>,
    /// `_longfile_salvage_seq`.
    pub salvage_seq: i64,
    /// `_longfile_voluntary_seal_used`.
    pub voluntary_seal_used: bool,
    /// `_longfile_roles_warned`: not part of a snapshot.
    pub roles_warned: bool,
    /// `_longfile_force_next_tool`: not part of a snapshot.
    pub force_next_tool: ForceHint,
}

/// The engine state's stall clock.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct StallClock {
    /// `_turns_since_last_byte_adding_mutation`.
    pub turns_since_last_byte_adding_mutation: i64,
    /// `_longfile_turn_added_bytes`.
    pub turn_added_bytes: bool,
}

/// What the decisions read of the engine's configuration.
#[derive(Clone, Copy)]
#[non_exhaustive]
pub struct LongfileCx<'a> {
    /// The run.
    pub run_id: &'a str,
    /// Its constants.
    pub rc: &'a LoopConstants,
    /// What the host's tools do.
    pub roles: &'a ToolRoleMap,
}

/// `byte_producing_tools(engine)` (`:95`).
pub fn byte_producing_tools(roles: &ToolRoleMap) -> BTreeSet<String> {
    roles.names_with(&BYTE_PRODUCING_ROLES)
}

/// `is_enabled(engine)` (`:194`).
pub fn is_enabled(rc: &LoopConstants) -> bool {
    rc.longfile_convergence_enabled
}

/// `forced_tool_name(engine, role)` (`:130`): the one name the host gave the
/// role, or `None` (said out loud).
pub fn forced_tool_name(cx: LongfileCx<'_>, role: ForcedRole) -> Option<String> {
    let name = cx.roles.sole_name(role.role());
    if name.is_none() {
        tracing::warn!(
            target: LOGGER,
            "DIAG longfile.unnamed_role run={} role={}: large-file convergence is enabled but the role map names no single tool for it",
            cx.run_id,
            role.role().as_str(),
        );
    }
    name
}

/// `sealing_tool_name(engine)` (`:149`).
pub fn sealing_tool_name(roles: &ToolRoleMap) -> Option<String> {
    roles.sole_name(ToolRole::FinalizesPath)
}

/// `_int_field(payload, key)` (`:199`): a strictly positive int, else `None`
/// (a bool, a float or a string is not an int).
pub fn int_field(payload: &serde_json::Map<String, Value>, key: &str) -> Option<i64> {
    match payload.get(key) {
        Some(Value::Number(n)) if n.is_i64() || n.is_u64() => {
            let value = n.as_i64()?;
            (value > 0).then_some(value)
        }
        _ => None,
    }
}

/// True iff the host declared `name` as continuing a file rather than replacing it. The two report
/// their bytes differently — an append states a delta and a cumulative total, an overwrite states
/// one number that is both.
pub fn appends(roles: &ToolRoleMap, name: &str) -> bool {
    roles.has_role(Some(name), ToolRole::AppendsPath)
}

/// `_parse_byte_result` (`:207`): `(delta, total, lines)` of a byte-producing
/// result, or `None`.
pub fn parse_byte_result(
    roles: &ToolRoleMap,
    tool_call: &ToolCall,
    content: &str,
) -> Option<(i64, Option<i64>, Option<i64>)> {
    if !byte_producing_tools(roles).contains(&tool_call.name) {
        return None;
    }
    let Ok(Value::Object(payload)) = serde_json::from_str::<Value>(content) else {
        return None;
    };
    if !appends(roles, &tool_call.name) {
        let written = int_field(&payload, "bytes_written")?;
        return Some((written, Some(written), None));
    }
    let appended = int_field(&payload, "bytes_appended")?;
    Some((
        appended,
        int_field(&payload, "bytes_total"),
        int_field(&payload, "line_count_total"),
    ))
}

/// The path a write call writes to, read through its path slot.
pub fn write_path<'a>(roles: &ToolRoleMap, tool_call: &'a ToolCall) -> Option<&'a str> {
    map_string_argument(&tool_call.arguments, ToolArgumentSlot::Path, roles)
}

/// `_finalize_floor(rc)` (`:506`): never below one byte.
pub fn finalize_floor(rc: &LoopConstants) -> i64 {
    // Truncated toward zero, as `int()`; the product of a count and a
    // fraction is far inside an i64.
    #[allow(
        clippy::cast_possible_truncation,
        reason = "int() of a byte floor times a fraction"
    )]
    let floor = (rc.longfile_expected_floor_bytes as f64 * rc.longfile_min_finalize_fraction)
        .trunc() as i64;
    floor.max(1)
}

impl LongfileState {
    /// The state's keys of `QueryEngine.snapshot()` (`query_engine.py:3320-3341`):
    /// the set sorted, the dict in insertion order. The stall clock's
    /// `turns_since_last_byte_adding_mutation` is the engine state's key.
    pub fn snapshot_fields(&self) -> Vec<(&'static str, Value)> {
        let appends: serde_json::Map<String, Value> = self
            .appends_per_path
            .iter()
            .map(|(path, count)| (path.clone(), Value::from(*count)))
            .collect();
        vec![
            ("longfile_forced_appends", Value::from(self.forced_appends)),
            (
                "longfile_forced_finalizes",
                Value::from(self.forced_finalizes),
            ),
            (
                "longfile_active_path",
                self.active_path.clone().map_or(Value::Null, Value::from),
            ),
            (
                "longfile_active_file_bytes",
                Value::from(self.active_file_bytes),
            ),
            (
                "longfile_active_file_lines",
                Value::from(self.active_file_lines),
            ),
            (
                "longfile_mutation_deltas",
                Value::from(self.mutation_deltas.clone()),
            ),
            (
                "longfile_last_mutation_truncated",
                Value::Bool(self.last_mutation_truncated),
            ),
            ("longfile_finalized", Value::Bool(self.finalized)),
            (
                "longfile_truncated_paths",
                Value::from(self.truncated_paths.iter().cloned().collect::<Vec<_>>()),
            ),
            ("longfile_appends_per_path", Value::Object(appends)),
            ("longfile_salvage_seq", Value::from(self.salvage_seq)),
            (
                "longfile_voluntary_seal_used",
                Value::Bool(self.voluntary_seal_used),
            ),
        ]
    }

    /// `_warn_no_byte_producing_tools` (`:112`): once per run.
    pub fn warn_no_byte_producing_tools(&mut self, cx: LongfileCx<'_>) {
        if self.roles_warned {
            return;
        }
        self.roles_warned = true;
        tracing::warn!(
            target: LOGGER,
            "DIAG longfile.no_byte_producing_tools run={}: large-file convergence is enabled but the role map declares no tool that produces bytes at a path; nothing will be tracked or driven",
            cx.run_id,
        );
    }

    /// `observe_tool_result(engine, tool_call, content, *, is_error,
    /// keep_truncated)` (`:259`).
    pub fn observe_tool_result(
        &mut self,
        cx: LongfileCx<'_>,
        clock: &mut StallClock,
        tool_call: &ToolCall,
        content: &str,
        is_error: bool,
        keep_truncated: bool,
    ) {
        if !is_enabled(cx.rc) {
            return;
        }
        if byte_producing_tools(cx.roles).is_empty() {
            self.warn_no_byte_producing_tools(cx);
            return;
        }
        if is_error {
            return;
        }
        if cx
            .roles
            .has_role(Some(&tool_call.name), ToolRole::FinalizesPath)
        {
            if let Some(active) = &self.active_path
                && write_path(cx.roles, tool_call) == Some(active.as_str())
            {
                self.finalized = true;
            }
            return;
        }
        let Some((delta, total, lines)) = parse_byte_result(cx.roles, tool_call, content) else {
            return;
        };
        let call_path = write_path(cx.roles, tool_call);
        match (&self.active_path, call_path) {
            (None, Some(path)) => self.active_path = Some(path.to_string()),
            (Some(active), Some(path)) if path != active => return,
            _ => {}
        }
        let total = total.unwrap_or(self.active_file_bytes + delta);
        let appending = appends(cx.roles, &tool_call.name);
        self.active_file_bytes = if appending { self.active_file_bytes } else { 0 }.max(total);
        self.active_file_lines = self.resolve_file_lines(cx, tool_call, lines);
        self.mutation_deltas.push(delta);
        if !keep_truncated {
            self.last_mutation_truncated = false;
        }
        clock.turns_since_last_byte_adding_mutation = 0;
        clock.turn_added_bytes = true;
        if appending && let Some(active) = &self.active_path {
            *self.appends_per_path.entry(active.clone()).or_insert(0) += 1;
        }
    }

    /// `_resolve_file_lines` (`:383`).
    pub fn resolve_file_lines(
        &self,
        cx: LongfileCx<'_>,
        tool_call: &ToolCall,
        reported: Option<i64>,
    ) -> i64 {
        if let Some(lines) = reported {
            return lines;
        }
        if !appends(cx.roles, &tool_call.name)
            && let Some(content) =
                map_string_argument(&tool_call.arguments, ToolArgumentSlot::Content, cx.roles)
        {
            return i64::try_from(content.matches('\n').count()).unwrap_or(i64::MAX) + 1;
        }
        self.active_file_lines
    }

    /// `note_truncated_mutation(engine, path)` (`:405`).
    pub fn note_truncated_mutation(&mut self, rc: &LoopConstants, path: Option<&str>) {
        if !is_enabled(rc) {
            return;
        }
        let Some(path) = path.filter(|p| !p.is_empty()) else {
            self.last_mutation_truncated = true;
            return;
        };
        match &self.active_path {
            None => self.active_path = Some(path.to_string()),
            Some(current) if current != path && !self.truncated_paths.contains(current) => {
                self.active_path = Some(path.to_string());
                self.active_file_bytes = 0;
                self.active_file_lines = 0;
                self.mutation_deltas = Vec::new();
            }
            _ => {}
        }
        self.last_mutation_truncated = true;
        self.truncated_paths.insert(path.to_string());
    }

    /// `active_file_bytes(engine)` (`:492`).
    pub fn active_file_bytes(&self) -> i64 {
        if self.active_path.is_none() {
            return 0;
        }
        self.active_file_bytes.max(0)
    }

    /// `finalize_permitted(engine)` (`:518`).
    pub fn finalize_permitted(&self, rc: &LoopConstants) -> bool {
        self.active_file_bytes() >= finalize_floor(rc)
    }

    /// Whether the file written is still below the size the run expects.
    pub fn below_expected_floor(&self, rc: &LoopConstants) -> bool {
        self.active_file_bytes() < rc.longfile_expected_floor_bytes
    }

    /// `plausibly_complete(engine)` (`:532`).
    pub fn plausibly_complete(&self, rc: &LoopConstants) -> bool {
        !self.below_expected_floor(rc) && !self.last_mutation_truncated
    }

    /// `_plateau_reached(engine)` (`:546`).
    pub fn plateau_reached(&self, rc: &LoopConstants) -> bool {
        let deltas = &self.mutation_deltas;
        if i64::try_from(deltas.len()).unwrap_or(i64::MAX) < rc.longfile_plateau_min_mutations {
            return false;
        }
        let Some(&last) = deltas.last() else {
            return false;
        };
        let sum: i128 = deltas.iter().map(|d| i128::from(*d)).sum();
        #[allow(
            clippy::cast_precision_loss,
            reason = "sum(deltas) / len(deltas) is a float division in the reference"
        )]
        let mean = sum as f64 / deltas.len() as f64;
        if mean <= 0.0 {
            return false;
        }
        #[allow(
            clippy::cast_precision_loss,
            reason = "an int compared with a float, as the reference compares them"
        )]
        let last = last as f64;
        last < rc.longfile_plateau_delta_fraction * mean
    }

    /// `active_path_truncation_seen(engine)` (`:563`).
    pub fn active_path_truncation_seen(&self) -> bool {
        self.active_path
            .as_ref()
            .is_some_and(|path| self.truncated_paths.contains(path))
    }

    /// `append_breaker_tripped(engine)` (`:580`).
    pub fn append_breaker_tripped(&self, rc: &LoopConstants) -> bool {
        let Some(path) = &self.active_path else {
            return false;
        };
        self.appends_per_path.get(path).copied().unwrap_or(0) >= rc.longfile_max_appends_per_path
    }

    /// `_stall_detected(engine)` (`:600`).
    pub fn stall_detected(&self, rc: &LoopConstants, clock: &StallClock) -> bool {
        if self.active_path.is_none() || self.active_file_bytes() <= 0 {
            return false;
        }
        if !self.active_path_truncation_seen() {
            return false;
        }
        clock.turns_since_last_byte_adding_mutation >= rc.longfile_stall_turns
    }

    /// `decide_next_forced_tool(engine)` (`:626`). Pure.
    pub fn decide_next_forced_tool(
        &self,
        rc: &LoopConstants,
        clock: &StallClock,
    ) -> Option<ForcedRole> {
        if !is_enabled(rc) || self.finalized {
            return None;
        }
        if self.active_path.is_none() || self.active_file_bytes() <= 0 {
            return None;
        }
        if !self.active_path_truncation_seen() {
            return None;
        }
        let finalize_budget = self.forced_finalizes < rc.longfile_max_forced_finalizes;
        let append_budget = self.forced_appends < rc.longfile_max_forced_appends;

        if finalize_budget
            && self.plausibly_complete(rc)
            && self.finalize_permitted(rc)
            && self.plateau_reached(rc)
        {
            return Some(ForcedRole::FinalizesPath);
        }
        if finalize_budget
            && self.finalize_permitted(rc)
            && self.forced_appends >= rc.longfile_max_forced_appends
            && !self.plausibly_complete(rc)
        {
            return Some(ForcedRole::FinalizesPath);
        }
        if self.append_breaker_tripped(rc) {
            if finalize_budget && self.finalize_permitted(rc) {
                return Some(ForcedRole::FinalizesPath);
            }
            return None;
        }
        if !self.stall_detected(rc, clock) {
            return None;
        }
        if !self.plausibly_complete(rc) && append_budget {
            return Some(ForcedRole::AppendsPath);
        }
        if finalize_budget && self.finalize_permitted(rc) {
            return Some(ForcedRole::FinalizesPath);
        }
        None
    }

    /// `terminal_seal_required(engine)` (`:717`). Pure.
    pub fn terminal_seal_required(&self, rc: &LoopConstants) -> bool {
        is_enabled(rc)
            && self.active_path_truncation_seen()
            && !self.finalized
            && self.finalize_permitted(rc)
            && self.forced_finalizes < rc.longfile_max_forced_finalizes
    }

    /// `commit_forced_append(engine)` (`:768`).
    pub fn commit_forced_append(&mut self, clock: &mut StallClock) {
        self.forced_appends += 1;
        clock.turns_since_last_byte_adding_mutation = 0;
    }

    /// `commit_forced_finalize(engine)` (`:785`).
    pub fn commit_forced_finalize(&mut self) {
        self.forced_finalizes += 1;
    }

    /// `set_force_next_tool(engine, tool_name)` (`:790`).
    pub fn set_force_next_tool(&mut self, tool_name: &str) {
        self.force_next_tool = ForceHint::Name(tool_name.to_string());
    }

    /// `peek_force_next_tool(engine)` (`:800`): a non-string hint reads as none.
    pub fn peek_force_next_tool(&self) -> Option<&str> {
        match &self.force_next_tool {
            ForceHint::Name(name) => Some(name),
            ForceHint::Unset | ForceHint::Other => None,
        }
    }

    /// `take_force_next_tool(engine)` (`:818`): consumed once.
    pub fn take_force_next_tool(&mut self) -> Option<String> {
        match std::mem::take(&mut self.force_next_tool) {
            ForceHint::Name(name) => Some(name),
            ForceHint::Unset | ForceHint::Other => None,
        }
    }

    /// `build_continue_message(engine)` (`:834`) over the engine's history.
    pub fn build_continue_message(
        &self,
        cx: LongfileCx<'_>,
        history: &HistorySnapshot,
    ) -> Result<String, FormatError> {
        let rc = cx.rc;
        let path = self.active_path.as_deref().unwrap_or(UNBOUND_PATH_DISPLAY);
        let tail = self.active_file_tail(cx, history, rc.longfile_tail_anchor_chars);
        let fields = [
            ("path", FormatValue::Str(path)),
            ("file_bytes", FormatValue::Int(self.active_file_bytes())),
            ("file_lines", FormatValue::Int(self.active_file_lines)),
            (
                "expected_floor_bytes",
                FormatValue::Int(rc.longfile_expected_floor_bytes),
            ),
            ("tail", FormatValue::Str(&tail)),
        ];
        let en = format_map(&rc.longfile_continue_message_en, &fields)?;
        let ru = format_map(&rc.longfile_continue_message_ru, &fields)?;
        Ok(format!("{en}\n\n{ru}"))
    }

    /// `_active_file_tail(engine, chars)` (`:870`).
    pub fn active_file_tail(
        &self,
        cx: LongfileCx<'_>,
        history: &HistorySnapshot,
        chars: i64,
    ) -> String {
        let Some(path) = self.active_path.as_deref().filter(|p| !p.is_empty()) else {
            return String::new();
        };
        if chars <= 0 {
            return String::new();
        }
        let producing = byte_producing_tools(cx.roles);
        let messages: Vec<_> = history.iter().collect();
        for message in messages.into_iter().rev() {
            for block in message.content_blocks.iter().rev() {
                let ContentBlock::ToolUse(tool_use) = block else {
                    continue;
                };
                // `_tool_use_block`: the arguments as a JSON object, else skip.
                let Ok(Value::Object(args)) =
                    serde_json::from_str::<Value>(&tool_use.arguments_json)
                else {
                    continue;
                };
                if !producing.contains(&tool_use.name) {
                    continue;
                }
                if map_string_argument(&args, ToolArgumentSlot::Path, cx.roles) != Some(path) {
                    continue;
                }
                if let Some(content) =
                    map_string_argument(&args, ToolArgumentSlot::Content, cx.roles)
                {
                    return py_tail(content, chars);
                }
            }
        }
        String::new()
    }
}

/// `register_turn_byte_production(engine, *, added_bytes)` (`:465`).
pub fn register_turn_byte_production(
    rc: &LoopConstants,
    clock: &mut StallClock,
    added_bytes: bool,
) {
    if !is_enabled(rc) {
        return;
    }
    if !added_bytes {
        clock.turns_since_last_byte_adding_mutation += 1;
    }
}

/// `register_completed_turn(engine)` (`:478`): the per-turn flag is read
/// and cleared whether or not the driver is enabled.
pub fn register_completed_turn(rc: &LoopConstants, clock: &mut StallClock) {
    let added = std::mem::take(&mut clock.turn_added_bytes);
    register_turn_byte_production(rc, clock, added);
}

/// `text[-chars:]` in characters.
fn py_tail(text: &str, chars: i64) -> String {
    let count = text.chars().count();
    let keep = usize::try_from(chars).unwrap_or(usize::MAX).min(count);
    text.chars().skip(count - keep).collect()
}

// ---- str.format_map with the reference's `_SafeFormatDict` -----------------

/// A value of the continue message's mapping.
#[derive(Clone, Copy, Debug)]
#[non_exhaustive]
pub enum FormatValue<'a> {
    /// A string.
    Str(&'a str),
    /// An integer.
    Int(i64),
}

/// `ValueError` of `str.format_map`, with the reference's message. A format
/// spec this translation does not implement is refused here too rather
/// than rendered differently.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("{0}")]
#[non_exhaustive]
pub struct FormatError(pub String);

/// `template.format_map(_SafeFormatDict(fields))`: an unknown name renders
/// as `{name}` and logs a warning.
pub fn format_map(
    template: &str,
    fields: &[(&str, FormatValue<'_>)],
) -> Result<String, FormatError> {
    render(template, fields, false).map_err(|e| match e {
        StrictFormatError::Value(e) => e,
        StrictFormatError::Key(name) => FormatError(format!("unknown placeholder {name}")),
    })
}

/// What `str.format(**fields)` raises.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum StrictFormatError {
    /// `ValueError`.
    #[error("{0}")]
    Value(FormatError),
    /// `KeyError(name)`: a placeholder `fields` does not name.
    #[error("{0}")]
    Key(String),
}

/// `template.format(**fields)`: an unknown name is a `KeyError`, as a plain
/// `str.format` raises it.
pub fn format_strict(
    template: &str,
    fields: &[(&str, FormatValue<'_>)],
) -> Result<String, StrictFormatError> {
    render(template, fields, true)
}

fn render(
    template: &str,
    fields: &[(&str, FormatValue<'_>)],
    strict: bool,
) -> Result<String, StrictFormatError> {
    let value = StrictFormatError::Value;
    let mut out = String::new();
    let mut chars = template.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                out.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                out.push('}');
            }
            '}' => {
                return Err(value(FormatError(
                    "Single '}' encountered in format string".into(),
                )));
            }
            '{' => {
                if chars.peek().is_none() {
                    return Err(value(FormatError(
                        "Single '{' encountered in format string".into(),
                    )));
                }
                let mut field = String::new();
                let mut depth = 1;
                loop {
                    let Some(next) = chars.next() else {
                        return Err(value(FormatError(
                            "expected '}' before end of string".into(),
                        )));
                    };
                    match next {
                        '{' => depth += 1,
                        '}' => {
                            depth -= 1;
                            if depth == 0 {
                                break;
                            }
                        }
                        _ => {}
                    }
                    field.push(next);
                }
                out.push_str(&render_field(&field, fields, strict)?);
            }
            other => out.push(other),
        }
    }
    Ok(out)
}

fn render_field(
    field: &str,
    fields: &[(&str, FormatValue<'_>)],
    strict: bool,
) -> Result<String, StrictFormatError> {
    let (head, spec) = match field.find(':') {
        Some(at) => (&field[..at], &field[at + 1..]),
        None => (field, ""),
    };
    let (name_part, conversion) = match head.find('!') {
        Some(at) => (&head[..at], Some(&head[at + 1..])),
        None => (head, None),
    };
    // The first name: up to `.` or `[`.
    let first_end = name_part.find(['.', '[']).unwrap_or(name_part.len());
    let first = &name_part[..first_end];
    if first.is_empty() || first.chars().all(|c| c.is_ascii_digit()) {
        return Err(StrictFormatError::Value(FormatError(
            "Format string contains positional fields".into(),
        )));
    }
    if first_end != name_part.len() || spec.contains('{') {
        return Err(StrictFormatError::Value(unsupported(field)));
    }
    let value = match fields.iter().find(|(name, _)| *name == first) {
        Some((_, value)) => *value,
        None if strict => return Err(StrictFormatError::Key(py_str_repr(first))),
        None => {
            tracing::warn!(
                target: LOGGER,
                "longfile continue message references unknown placeholder {}; known keys are path, file_bytes, file_lines, expected_floor_bytes, tail",
                py_str_repr(first),
            );
            let literal = format!("{{{first}}}");
            return apply_conversion_and_spec(FormatValue::Str(&literal), conversion, spec, field)
                .map_err(StrictFormatError::Value);
        }
    };
    apply_conversion_and_spec(value, conversion, spec, field).map_err(StrictFormatError::Value)
}

fn unsupported(field: &str) -> FormatError {
    FormatError(format!(
        "format field {{{field}}} uses a form of str.format this runtime does not render"
    ))
}

fn apply_conversion_and_spec(
    value: FormatValue<'_>,
    conversion: Option<&str>,
    spec: &str,
    field: &str,
) -> Result<String, FormatError> {
    let value_text = match conversion {
        None | Some("s") => None,
        Some("r") => Some(match value {
            FormatValue::Str(text) => py_str_repr(text),
            FormatValue::Int(n) => n.to_string(),
        }),
        Some(_) => return Err(unsupported(field)),
    };
    let (text, numeric) = match (value_text, value) {
        (Some(text), _) => (text, false),
        (None, FormatValue::Str(text)) => (text.to_string(), false),
        (None, FormatValue::Int(n)) => (n.to_string(), true),
    };
    if spec.is_empty() {
        return Ok(text);
    }
    apply_spec(&text, numeric, spec).ok_or_else(|| unsupported(field))
}

/// `[[fill]align][width][,|_]` - the part of the format mini-language a
/// message template plausibly uses.
fn apply_spec(text: &str, numeric: bool, spec: &str) -> Option<String> {
    let chars: Vec<char> = spec.chars().collect();
    let mut i = 0;
    let is_align = |c: char| matches!(c, '<' | '>' | '^');
    let (fill, align) = if chars.len() >= 2 && is_align(chars[1]) {
        i = 2;
        (chars[0], Some(chars[1]))
    } else if !chars.is_empty() && is_align(chars[0]) {
        i = 1;
        (' ', Some(chars[0]))
    } else {
        (' ', None)
    };
    let digits: String = chars[i..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .collect();
    i += digits.chars().count();
    let width: usize = if digits.is_empty() {
        0
    } else {
        digits.parse().ok()?
    };
    let grouping = chars.get(i).copied().filter(|c| *c == ',' || *c == '_');
    if grouping.is_some() {
        i += 1;
    }
    if i != chars.len() || (grouping.is_some() && !numeric) {
        return None;
    }
    let body = match grouping {
        Some(sep) => group_digits(text, sep),
        None => text.to_string(),
    };
    let len = body.chars().count();
    if len >= width {
        return Some(body);
    }
    let pad = width - len;
    let align = align.unwrap_or(if numeric { '>' } else { '<' });
    let fill_n = |n: usize| std::iter::repeat_n(fill, n).collect::<String>();
    Some(match align {
        '<' => format!("{body}{}", fill_n(pad)),
        '>' => format!("{}{body}", fill_n(pad)),
        _ => format!("{}{body}{}", fill_n(pad / 2), fill_n(pad - pad / 2)),
    })
}

fn group_digits(text: &str, sep: char) -> String {
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => ("-", rest),
        None => ("", text),
    };
    let mut out = String::new();
    for (index, c) in digits.chars().enumerate() {
        if index > 0 && (digits.len() - index).is_multiple_of(3) {
            out.push(sep);
        }
        out.push(c);
    }
    format!("{sign}{out}")
}

/// `repr()` of a `str`.
pub(crate) fn py_str_repr(text: &str) -> String {
    let quote = if text.contains('\'') && !text.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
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

// ---- over the engine --------------------------------------------------------

/// Run `f` on the engine's convergence state and stall clock, with its
/// configuration, for code that holds no state lock of the engine (the
/// binding).
///
/// `f` works on copies taken out of the engine (the slot, and the clock of
/// the engine state), stored back after it returns: no lock is held while
/// `f` runs, so the records it logs reach `logging` at once, and the two
/// locks of one level are never held together.
pub fn with_state<R>(
    engine: &QueryEngine,
    f: impl FnOnce(&mut LongfileState, &mut StallClock, LongfileCx<'_>) -> R,
) -> R {
    let config = engine.config();
    let cx = LongfileCx {
        run_id: &config.run_id,
        rc: &config.rc,
        roles: &config.tool_roles,
    };
    let mut clock = engine.with_state_host(|s| StallClock {
        turns_since_last_byte_adding_mutation: s.turns_since_last_byte_adding_mutation,
        turn_added_bytes: s.longfile_turn_added_bytes,
    });
    let mut state = engine
        .slots()
        .with_unwitnessed(|state: &mut LongfileState| state.clone());
    let (clock_before, state_before) = (clock, state.clone());
    let result = f(&mut state, &mut clock, cx);
    if state != state_before {
        engine
            .slots()
            .with_unwitnessed(|slot: &mut LongfileState| *slot = state);
    }
    if clock != clock_before {
        engine.with_state_host(|s| {
            s.turns_since_last_byte_adding_mutation = clock.turns_since_last_byte_adding_mutation;
            s.longfile_turn_added_bytes = clock.turn_added_bytes;
        });
    }
    result
}

/// `terminal_seal_required(engine)`.
pub fn terminal_seal_required(engine: &QueryEngine) -> bool {
    with_state(engine, |state, _, cx| state.terminal_seal_required(cx.rc))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn roles() -> ToolRoleMap {
        ToolRoleMap::declare(
            [
                ("Write".to_owned(), vec![ToolRole::WritesPath]),
                ("AppendFile".to_owned(), vec![ToolRole::AppendsPath]),
                ("FinalizeFile".to_owned(), vec![ToolRole::FinalizesPath]),
                ("Read".to_owned(), vec![ToolRole::ReadsPath]),
            ],
            [(ToolArgumentSlot::Content, vec!["content".to_owned()])],
        )
    }

    fn rc() -> LoopConstants {
        LoopConstants {
            longfile_convergence_enabled: true,
            ..LoopConstants::default()
        }
    }

    fn call(name: &str, args: Value) -> ToolCall {
        serde_json::from_value(json!({"id": "c", "name": name, "arguments": args})).unwrap()
    }

    #[test]
    fn a_truncated_file_that_stalls_gets_an_append_forced() {
        let (rc, roles) = (rc(), roles());
        let cx = LongfileCx {
            run_id: "r",
            rc: &rc,
            roles: &roles,
        };
        let mut s = LongfileState::default();
        let mut clock = StallClock::default();
        s.note_truncated_mutation(&rc, Some("big.md"));
        s.observe_tool_result(
            cx,
            &mut clock,
            &call("Write", json!({"path": "big.md", "content": "a\nb"})),
            r#"{"bytes_written": 100}"#,
            false,
            false,
        );
        assert_eq!(s.active_file_bytes(), 100);
        assert_eq!(s.active_file_lines, 2);
        assert!(clock.turn_added_bytes);
        register_completed_turn(&rc, &mut clock);
        assert!(!clock.turn_added_bytes);
        assert_eq!(s.decide_next_forced_tool(&rc, &clock), None);
        for _ in 0..rc.longfile_stall_turns {
            register_completed_turn(&rc, &mut clock);
        }
        assert_eq!(
            s.decide_next_forced_tool(&rc, &clock),
            Some(ForcedRole::AppendsPath)
        );
        s.commit_forced_append(&mut clock);
        assert_eq!(clock.turns_since_last_byte_adding_mutation, 0);
    }

    #[test]
    fn side_file_writes_are_ignored() {
        let (rc, roles) = (rc(), roles());
        let cx = LongfileCx {
            run_id: "r",
            rc: &rc,
            roles: &roles,
        };
        let mut s = LongfileState::default();
        let mut clock = StallClock::default();
        s.note_truncated_mutation(&rc, Some("big.md"));
        s.observe_tool_result(
            cx,
            &mut clock,
            &call("Write", json!({"path": "note.md"})),
            r#"{"bytes_written": 5}"#,
            false,
            false,
        );
        assert_eq!(s.active_file_bytes(), 0);
        assert!(!clock.turn_added_bytes);
        // A bool is not an int.
        s.observe_tool_result(
            cx,
            &mut clock,
            &call("Write", json!({"path": "big.md"})),
            r#"{"bytes_written": true}"#,
            false,
            false,
        );
        assert!(s.mutation_deltas.is_empty());
    }

    #[test]
    fn appends_count_per_path_and_fall_back_to_running_size() {
        let (rc, roles) = (rc(), roles());
        let cx = LongfileCx {
            run_id: "r",
            rc: &rc,
            roles: &roles,
        };
        let mut s = LongfileState::default();
        let mut clock = StallClock::default();
        s.observe_tool_result(
            cx,
            &mut clock,
            &call("AppendFile", json!({"file_path": "f"})),
            r#"{"bytes_appended": 10}"#,
            false,
            false,
        );
        s.observe_tool_result(
            cx,
            &mut clock,
            &call("AppendFile", json!({"file_path": "f"})),
            r#"{"bytes_appended": 7, "line_count_total": 3}"#,
            false,
            false,
        );
        assert_eq!(s.active_file_bytes(), 17);
        assert_eq!(s.active_file_lines, 3);
        assert_eq!(s.appends_per_path.get("f"), Some(&2));
    }

    #[test]
    fn the_empty_file_is_never_sealed() {
        let rc = rc();
        let mut s = LongfileState::default();
        s.note_truncated_mutation(&rc, Some("f"));
        assert!(!s.terminal_seal_required(&rc));
        s.active_file_bytes = rc.longfile_expected_floor_bytes;
        assert!(s.terminal_seal_required(&rc));
        assert_eq!(finalize_floor(&rc).max(1), finalize_floor(&rc));
    }

    #[test]
    fn hints_ignore_non_strings() {
        let mut s = LongfileState {
            force_next_tool: ForceHint::Other,
            ..LongfileState::default()
        };
        assert_eq!(s.peek_force_next_tool(), None);
        assert_eq!(s.take_force_next_tool(), None);
        assert_eq!(s.force_next_tool, ForceHint::Unset);
        s.set_force_next_tool("AppendFile");
        assert_eq!(s.peek_force_next_tool(), Some("AppendFile"));
        assert_eq!(s.take_force_next_tool().as_deref(), Some("AppendFile"));
        assert_eq!(s.peek_force_next_tool(), None);
    }

    #[test]
    fn format_map_tolerates_unknown_names() {
        let fields = [
            ("path", FormatValue::Str("a.md")),
            ("file_bytes", FormatValue::Int(1234567)),
        ];
        assert_eq!(
            format_map("{path} {bytes} {{x}} {file_bytes:,}", &fields).unwrap(),
            "a.md {bytes} {x} 1,234,567"
        );
        assert_eq!(format_map("{path!r:>8}", &fields).unwrap(), "  'a.md'");
        assert_eq!(
            format_map("}", &fields).unwrap_err().0,
            "Single '}' encountered in format string"
        );
        assert_eq!(
            format_map("{", &fields).unwrap_err().0,
            "Single '{' encountered in format string"
        );
        assert_eq!(
            format_map("{path", &fields).unwrap_err().0,
            "expected '}' before end of string"
        );
        assert_eq!(
            format_map("{0}", &fields).unwrap_err().0,
            "Format string contains positional fields"
        );
        assert!(format_map("{path:%Y}", &fields).is_err());
    }

    #[test]
    fn tail_reads_the_last_write_to_the_active_path() {
        let (rc, roles) = (rc(), roles());
        let cx = LongfileCx {
            run_id: "r",
            rc: &rc,
            roles: &roles,
        };
        let s = LongfileState {
            active_path: Some("f".into()),
            ..LongfileState::default()
        };
        let block = |path: &str, content: &str| {
            crate::contracts::types::Message::new(
                crate::contracts::types::MessageRole::Assistant,
                vec![ContentBlock::ToolUse(
                    crate::contracts::types::ToolUseBlock {
                        tool_call_id: "t".into(),
                        name: "AppendFile".into(),
                        arguments_json: json!({"path": path, "content": content}).to_string(),
                    },
                )],
            )
        };
        let history: HistorySnapshot = vec![block("f", "first"), block("other", "nope")].into();
        assert_eq!(s.active_file_tail(cx, &history, 3), "rst");
        assert_eq!(s.active_file_tail(cx, &history, 0), "");
    }
}
